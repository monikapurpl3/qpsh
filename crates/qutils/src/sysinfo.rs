//! System information and process applets: uname arch nproc whoami logname
//! id groups hostname getconf kill ps tty stty clear sync sleep usleep
//! timeout nice nohup env printenv.

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Duration;

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};
use crate::win;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[
    ("uname", uname),
    ("arch", arch),
    ("nproc", nproc),
    ("whoami", whoami),
    ("logname", logname),
    ("id", id),
    ("groups", groups),
    ("hostname", hostname),
    ("getconf", getconf),
    ("kill", kill),
    ("ps", ps),
    ("tty", tty),
    ("stty", stty),
    ("sync", sync),
    ("sleep", sleep),
    ("usleep", usleep),
    ("timeout", timeout),
    ("nice", nice),
    ("nohup", nohup),
    ("env", env),
    ("printenv", printenv),
];

fn emit(ctx: &mut Ctx, prog: &str, s: &str, status: i32) -> i32 {
    match ctx.stdout.write_all(&qcore::bytes::raw(s)).and_then(|_| ctx.stdout.flush()) {
        Ok(()) => status,
        Err(e) => common::write_failed(ctx.stderr, prog, &e),
    }
}

/// Parse simple options (`flags` are option chars without arguments) and
/// handle --help/--version. Returns (set flags, operands) or an exit code.
fn simple_opts(args: &[String], ctx: &mut Ctx, prog: &str, spec: &str, longs: &'static [LongOpt], help: &str) -> Result<(Vec<(char, Option<String>)>, Vec<String>), i32> {
    let mut g = Getopt::new(args, spec, longs);
    let mut v = Vec::new();
    while let Some(r) = g.next() {
        match r {
            Ok((HELP, _)) => return Err(common::help(ctx.stdout, help)),
            Ok((VERSION_OPT, _)) => return Err(common::version(ctx.stdout, prog)),
            Ok(x) => v.push(x),
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return Err(1);
            }
        }
    }
    Ok((v, g.operands()))
}

// ---------------------------------------------------------------------------
// uname / arch / nproc / whoami / logname / id / groups / hostname
// ---------------------------------------------------------------------------

fn machine() -> &'static str {
    match std::env::consts::ARCH {
        "x86" => "i686",
        a => a,
    }
}

/// `uname [-asnrvmpio]`
pub fn uname(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("all", HasArg::No, 'a'),
        lo("kernel-name", HasArg::No, 's'),
        lo("nodename", HasArg::No, 'n'),
        lo("kernel-release", HasArg::No, 'r'),
        lo("kernel-version", HasArg::No, 'v'),
        lo("machine", HasArg::No, 'm'),
        lo("processor", HasArg::No, 'p'),
        lo("hardware-platform", HasArg::No, 'i'),
        lo("operating-system", HasArg::No, 'o'),
    ];
    let help = "Usage: uname [OPTION]...\nPrint certain system information.  With no OPTION, same as -s.\n\n  -a, --all  -s, --kernel-name  -n, --nodename  -r, --kernel-release\n  -v, --kernel-version  -m, --machine  -p, --processor\n  -i, --hardware-platform  -o, --operating-system\n";
    let (opts, ops) = match simple_opts(args, ctx, "uname", "asnrvmpio", L, help) {
        Ok(x) => x,
        Err(c) => return c,
    };
    if let Some(x) = ops.first() {
        common::usage_err(ctx.stderr, "uname", format!("extra operand {}", squote(x)));
        return 1;
    }
    let mut want: Vec<char> = opts.iter().map(|o| o.0).collect();
    if want.contains(&'a') {
        want = "snrvmpio".chars().collect();
    }
    if want.is_empty() {
        want.push('s');
    }
    let (maj, min, build) = win::os_version();
    let mut parts = Vec::new();
    for c in "snrvmpio".chars() {
        if !want.contains(&c) {
            continue;
        }
        parts.push(match c {
            // What Git Bash and MSYS2's MINGW64 shell report: config.guess
            // and configure scripts know it as native Windows (x86_64-pc-
            // mingw64); they don't know "Windows_NT".
            's' => format!("MINGW64_NT-{maj}.{min}-{build}"),
            'n' => win::computer_name(1),
            'r' => format!("{maj}.{min}.{build}"),
            'v' => format!("#{build}"),
            'o' => "Windows".to_string(),
            _ => machine().to_string(),
        });
    }
    emit(ctx, "uname", &format!("{}\n", parts.join(" ")), 0)
}

/// `arch`
pub fn arch(args: &[String], ctx: &mut Ctx) -> i32 {
    match simple_opts(args, ctx, "arch", "", &[], "Usage: arch [OPTION]...\nPrint machine architecture.\n") {
        Ok((_, ops)) if !ops.is_empty() => {
            common::usage_err(ctx.stderr, "arch", format!("extra operand {}", squote(&ops[0])));
            1
        }
        Ok(_) => emit(ctx, "arch", &format!("{}\n", machine()), 0),
        Err(c) => c,
    }
}

/// `nproc [--all] [--ignore=N]`
pub fn nproc(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("all", HasArg::No, 'a'), lo("ignore", HasArg::Req, 'i')];
    let (opts, _) = match simple_opts(args, ctx, "nproc", "", L, "Usage: nproc [OPTION]...\nPrint the number of processing units available to the current process.\n\n      --all       print the number of installed processors\n      --ignore=N  if possible, exclude N processing units\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    let mut all = false;
    let mut ignore = 0u64;
    for (c, v) in opts {
        match c {
            'a' => all = true,
            'i' => match v.as_deref().and_then(|s| s.trim().parse::<u64>().ok()) {
                Some(n) => ignore = n,
                None => {
                    common::err(ctx.stderr, "nproc", format!("invalid number: {}", squote(&v.unwrap_or_default())));
                    return 1;
                }
            },
            _ => {}
        }
    }
    let hw = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
    let mut n = hw;
    if !all {
        let env_n = |k: &str| ctx.var(k).and_then(|s| s.split(',').next().and_then(|x| x.trim().parse::<u64>().ok())).filter(|&x| x > 0);
        if let Some(x) = env_n("OMP_NUM_THREADS") {
            n = x;
        }
        if let Some(lim) = env_n("OMP_THREAD_LIMIT") {
            n = n.min(lim);
        }
    }
    let n = n.saturating_sub(ignore).max(1);
    emit(ctx, "nproc", &format!("{n}\n"), 0)
}

/// `whoami`
pub fn whoami(args: &[String], ctx: &mut Ctx) -> i32 {
    match simple_opts(args, ctx, "whoami", "", &[], "Usage: whoami [OPTION]...\nPrint the user name associated with the current effective user ID.\n") {
        Ok((_, ops)) if !ops.is_empty() => {
            common::usage_err(ctx.stderr, "whoami", format!("extra operand {}", squote(&ops[0])));
            1
        }
        Ok(_) => emit(ctx, "whoami", &format!("{}\n", win::user_name()), 0),
        Err(c) => c,
    }
}

/// `logname`
pub fn logname(args: &[String], ctx: &mut Ctx) -> i32 {
    match simple_opts(args, ctx, "logname", "", &[], "Usage: logname [OPTION]\nPrint the user's login name.\n") {
        Ok(_) => emit(ctx, "logname", &format!("{}\n", win::user_name()), 0),
        Err(c) => c,
    }
}

const UID: u32 = 1000;

fn known_user(name: &str) -> bool {
    name.eq_ignore_ascii_case(win::user_name()) || name == UID.to_string()
}

/// `id [-u|-g|-G] [-n] [-r] [-z] [USER]`
pub fn id(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("user", HasArg::No, 'u'),
        lo("group", HasArg::No, 'g'),
        lo("groups", HasArg::No, 'G'),
        lo("name", HasArg::No, 'n'),
        lo("real", HasArg::No, 'r'),
        lo("zero", HasArg::No, 'z'),
    ];
    let (opts, ops) = match simple_opts(args, ctx, "id", "ugGnrza", L, "Usage: id [OPTION]... [USER]...\nPrint user and group information for each specified USER,\nor (when USER omitted) for the current process.\n\n  -g, --group   print only the effective group ID\n  -G, --groups  print all group IDs\n  -n, --name    print a name instead of a number, for -u,-g,-G\n  -r, --real    print the real ID instead of the effective ID, with -u,-g,-G\n  -u, --user    print only the effective user ID\n  -z, --zero    delimit entries with NUL characters\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    let has = |c: char| opts.iter().any(|o| o.0 == c);
    let which: Vec<char> = opts.iter().map(|o| o.0).filter(|c| "ugG".contains(*c)).collect();
    if which.len() > 1 {
        common::usage_err(ctx.stderr, "id", "cannot print \"only\" of more than one choice");
        return 1;
    }
    if which.is_empty() && (has('n') || has('r')) {
        common::usage_err(ctx.stderr, "id", "cannot print only names or real IDs in default format");
        return 1;
    }
    let user = win::user_name();
    let users: Vec<String> = if ops.is_empty() { vec![user.to_string()] } else { ops };
    let mut out = String::new();
    let mut status = 0;
    let end = if has('z') { '\0' } else { '\n' };
    for u in &users {
        if !known_user(u) {
            common::err(ctx.stderr, "id", format!("{}: no such user", squote(u)));
            status = 1;
            continue;
        }
        let v = if which.is_empty() {
            format!("uid={UID}({user}) gid={UID}({user}) groups={UID}({user})")
        } else if has('n') {
            user.to_string()
        } else {
            UID.to_string()
        };
        out.push_str(&v);
        out.push(end);
    }
    emit(ctx, "id", &out, status)
}

/// `groups [USER]...`
pub fn groups(args: &[String], ctx: &mut Ctx) -> i32 {
    let (_, ops) = match simple_opts(args, ctx, "groups", "", &[], "Usage: groups [OPTION]... [USERNAME]...\nPrint group memberships for each USERNAME or, if no USERNAME is specified, for the current process.\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    let user = win::user_name();
    if ops.is_empty() {
        return emit(ctx, "groups", &format!("{user}\n"), 0);
    }
    let mut out = String::new();
    let mut status = 0;
    for u in &ops {
        if known_user(u) {
            out.push_str(&format!("{u} : {user}\n"));
        } else {
            common::err(ctx.stderr, "groups", format!("{}: no such user", squote(u)));
            status = 1;
        }
    }
    emit(ctx, "groups", &out, status)
}

/// `hostname [-s|-f|-d|-i]`
pub fn hostname(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("short", HasArg::No, 's'),
        lo("fqdn", HasArg::No, 'f'),
        lo("long", HasArg::No, 'f'),
        lo("domain", HasArg::No, 'd'),
        lo("ip-address", HasArg::No, 'i'),
    ];
    let (opts, ops) = match simple_opts(args, ctx, "hostname", "sfdiA", L, "Usage: hostname [-s|-f|-d|-i]\nShow the system's host name.\n\n  -s, --short   short host name\n  -f, --fqdn    long host name (FQDN)\n  -d, --domain  DNS domain name\n  -i            addresses for the host name\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    if !ops.is_empty() {
        common::err(ctx.stderr, "hostname", "you must be root to change the host name");
        return 1;
    }
    let host = win::computer_name(1);
    let s = match opts.last().map(|o| o.0) {
        Some('s') => host.split('.').next().unwrap_or("").to_string(),
        Some('f') | Some('A') => {
            let f = win::computer_name(3);
            if f.is_empty() { host } else { f }
        }
        Some('d') => win::computer_name(2),
        Some('i') => "127.0.0.1".to_string(),
        _ => host,
    };
    emit(ctx, "hostname", &format!("{s}\n"), 0)
}

fn getconf_table() -> Vec<(&'static str, String)> {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).to_string();
    let mut v: Vec<(&'static str, String)> = vec![
        ("ARG_MAX", "32767".into()),
        ("CHILD_MAX", "32767".into()),
        ("CLK_TCK", "100".into()),
        ("HOST_NAME_MAX", "255".into()),
        ("LINE_MAX", "2048".into()),
        ("LOGIN_NAME_MAX", "256".into()),
        ("LONG_BIT", "64".into()),
        ("NAME_MAX", "255".into()),
        ("NGROUPS_MAX", "65536".into()),
        ("OPEN_MAX", "8192".into()),
        ("PAGESIZE", "4096".into()),
        ("PAGE_SIZE", "4096".into()),
        ("PATH_MAX", "32767".into()),
        ("PIPE_BUF", "4096".into()),
        ("SSIZE_MAX", i64::MAX.to_string()),
        ("INT_MAX", i32::MAX.to_string()),
        ("INT_MIN", i32::MIN.to_string()),
        ("LONG_MAX", i64::MAX.to_string()),
        ("UINT_MAX", u32::MAX.to_string()),
        ("CHAR_BIT", "8".into()),
        ("WORD_BIT", "32".into()),
        ("TZNAME_MAX", "255".into()),
        ("SYMLOOP_MAX", "63".into()),
        ("_POSIX_VERSION", "200809".into()),
        ("_POSIX2_VERSION", "200809".into()),
        ("POSIX_VERSION", "200809".into()),
        ("POSIX2_VERSION", "200809".into()),
        ("_NPROCESSORS_CONF", cpus.clone()),
        ("_NPROCESSORS_ONLN", cpus),
        ("GNU_LIBC_VERSION", "qpsh".into()),
        ("PATH", "/usr/bin:/bin".into()),
        ("CS_PATH", "/usr/bin:/bin".into()),
    ];
    v.sort_by(|a, b| a.0.cmp(b.0));
    v
}

const GETCONF_L: &[LongOpt] = &[lo("all", HasArg::No, 'a')];

/// `getconf -a | NAME [PATH]`
pub fn getconf(args: &[String], ctx: &mut Ctx) -> i32 {
    let (opts, ops) = match simple_opts(args, ctx, "getconf", "av:", GETCONF_L, "Usage: getconf [-v SPEC] VAR\n  or:  getconf [-v SPEC] PATH_VAR PATH\n  or:  getconf -a\nGet the configuration value for variable VAR.\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    let table = getconf_table();
    if opts.iter().any(|o| o.0 == 'a') {
        let mut s = String::new();
        for (k, v) in &table {
            s.push_str(&format!("{k:<35} {v}\n"));
        }
        return emit(ctx, "getconf", &s, 0);
    }
    let Some(name) = ops.first() else {
        common::usage_err(ctx.stderr, "getconf", "missing operand");
        return 1;
    };
    let key = name.strip_prefix("_SC_").or(name.strip_prefix("_PC_")).or(name.strip_prefix("_CS_")).unwrap_or(name);
    match table.iter().find(|(k, _)| *k == key || k.trim_start_matches('_') == key) {
        Some((_, v)) => emit(ctx, "getconf", &format!("{v}\n"), 0),
        None => {
            common::err(ctx.stderr, "getconf", format!("Unrecognized variable {}", squote(name)));
            1
        }
    }
}

// ---------------------------------------------------------------------------
// kill / ps
// ---------------------------------------------------------------------------

const SIGNALS: &[(&str, i32)] = &[
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("BUS", 7),
    ("FPE", 8),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("STKFLT", 16),
    ("CHLD", 17),
    ("CONT", 18),
    ("STOP", 19),
    ("TSTP", 20),
    ("TTIN", 21),
    ("TTOU", 22),
    ("URG", 23),
    ("XCPU", 24),
    ("XFSZ", 25),
    ("VTALRM", 26),
    ("PROF", 27),
    ("WINCH", 28),
    ("IO", 29),
    ("PWR", 30),
    ("SYS", 31),
];

/// Signal number from a name ("TERM", "SIGTERM", "term") or number.
pub fn signal_number(s: &str) -> Option<i32> {
    if let Ok(n) = s.parse::<i32>() {
        return if (0..=64).contains(&n) { Some(n) } else { None };
    }
    let u = s.to_ascii_uppercase();
    let u = u.strip_prefix("SIG").unwrap_or(&u);
    match u {
        "IOT" => return Some(6),
        "POLL" => return Some(29),
        "CLD" => return Some(17),
        "EXIT" | "NULL" => return Some(0),
        _ => {}
    }
    SIGNALS.iter().find(|(n, _)| *n == u).map(|(_, v)| *v)
}

fn signal_name(n: i32) -> Option<&'static str> {
    SIGNALS.iter().find(|(_, v)| *v == n).map(|(k, _)| *k)
}

/// `kill [-s SIG | -SIG | -n NUM] PID...` / `kill -l [SIG]...` / `kill -L`
pub fn kill(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut sig = 15;
    let mut i = 1;
    let mut list = false;
    let mut table = false;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--" => {
                i += 1;
                break;
            }
            "--help" => return common::help(ctx.stdout, "Usage: kill [-s SIGNAL | -SIGNAL] PID...\n  or:  kill -l [SIGNAL]...\n  or:  kill -L\nSend signals to processes, or list signals.\n\n  -s, --signal=SIGNAL, -SIGNAL  specify the signal to be sent\n  -l, --list    list signal names, or convert signal names to/from numbers\n  -L, -t, --table  print a table of signal information\n\nOn Windows every terminating signal ends the process (exit status 128+SIG);\nsignal 0 only checks that the process exists.\n"),
            "--version" => return common::version(ctx.stdout, "kill"),
            "-l" | "--list" => {
                list = true;
                i += 1;
            }
            "-L" | "-t" | "--table" => {
                table = true;
                i += 1;
            }
            "-s" | "-n" | "--signal" => {
                let Some(v) = args.get(i + 1) else {
                    common::usage_err(ctx.stderr, "kill", format!("option requires an argument -- '{}'", &a[1..2]));
                    return 1;
                };
                match signal_number(v) {
                    Some(n) => sig = n,
                    None => {
                        common::err(ctx.stderr, "kill", format!("{}: invalid signal", v));
                        return 1;
                    }
                }
                i += 2;
            }
            _ if a.starts_with("--signal=") => {
                let v = &a[9..];
                match signal_number(v) {
                    Some(n) => sig = n,
                    None => {
                        common::err(ctx.stderr, "kill", format!("{}: invalid signal", v));
                        return 1;
                    }
                }
                i += 1;
            }
            _ if a.starts_with('-') && a.len() > 1 && !list => {
                match signal_number(&a[1..]) {
                    Some(n) => sig = n,
                    None => {
                        if a[1..].parse::<i64>().is_ok() {
                            // A negative PID (process group): not supported.
                            break;
                        }
                        common::err(ctx.stderr, "kill", format!("{}: invalid signal", &a[1..]));
                        return 1;
                    }
                }
                i += 1;
            }
            _ => break,
        }
    }
    let rest = &args[i.min(args.len())..];
    if table {
        let mut s = String::new();
        for (n, v) in SIGNALS {
            s.push_str(&format!("{v:>2} {n}\n"));
        }
        return emit(ctx, "kill", &s, 0);
    }
    if list {
        let mut s = String::new();
        let mut status = 0;
        if rest.is_empty() {
            for (n, _) in SIGNALS {
                s.push_str(n);
                s.push('\n');
            }
        }
        for r in rest {
            if let Ok(n) = r.parse::<i32>() {
                let n = if n > 128 { n - 128 } else { n };
                match signal_name(n) {
                    Some(name) => s.push_str(&format!("{name}\n")),
                    None => {
                        common::err(ctx.stderr, "kill", format!("{}: invalid signal", r));
                        status = 1;
                    }
                }
            } else {
                match signal_number(r) {
                    Some(n) => s.push_str(&format!("{n}\n")),
                    None => {
                        common::err(ctx.stderr, "kill", format!("{}: invalid signal", r));
                        status = 1;
                    }
                }
            }
        }
        return emit(ctx, "kill", &s, status);
    }
    if rest.is_empty() {
        common::usage_err(ctx.stderr, "kill", "no process ID specified");
        return 1;
    }
    let mut status = 0;
    // Signals whose default action is "ignore" or "stop/continue" cannot be
    // delivered on Windows; they only check the process exists.
    let probe = matches!(sig, 0 | 17 | 18 | 19 | 20 | 21 | 22 | 23 | 28);
    for p in rest {
        let pid = match p.parse::<i64>() {
            Ok(n) if n > 0 && n <= u32::MAX as i64 => n as u32,
            Ok(n) if n <= 0 => {
                common::err(ctx.stderr, "kill", format!("({p}) - process groups are not supported"));
                status = 1;
                continue;
            }
            _ => {
                common::err(ctx.stderr, "kill", format!("{}: arguments must be process or job IDs", p));
                status = 1;
                continue;
            }
        };
        if let Err(e) = win::kill_process(pid, 128 + sig as u32, probe) {
            let msg = if e.kind() == std::io::ErrorKind::NotFound { "No such process".to_string() } else { qcore::strerror(&e) };
            common::err(ctx.stderr, "kill", format!("({pid}) - {msg}"));
            status = 1;
        }
    }
    status
}

/// Letters of `ps` that are written together (`-eo pid,args`, `axo pid`, `-fp 1`) without
/// the last one, which has a value: that gets a word of its own.
fn ps_words(args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut value = false;
    for (n, a) in args.iter().enumerate() {
        let letters = a.strip_prefix('-').unwrap_or(a);
        let at = letters.find(['o', 'p', 'C']).filter(|k| letters[..*k].bytes().all(|c| c.is_ascii_alphabetic()));
        match at {
            _ if n == 0 || value || letters.starts_with('-') => value = false,
            Some(k) => {
                if k > 0 {
                    out.push(a[..a.len() - letters.len() + k].to_string());
                }
                out.push(format!("-{}", &letters[k..]));
                value = letters.len() == k + 1;
                continue;
            }
            None => {}
        }
        out.push(a.clone());
    }
    out
}

/// `ps [-e|-A|aux] [-f] [-p PID[,PID]] [-o FIELDS] [--no-headers]`
pub fn ps(args: &[String], ctx: &mut Ctx) -> i32 {
    let args = &ps_words(args);
    let mut all = false;
    let mut full = false;
    let mut bsd = false;
    let mut headers = true;
    let mut pids: Vec<u32> = Vec::new();
    let mut fields: Vec<(String, Option<String>)> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let take = |i: &mut usize, inline: &str| -> Option<String> {
            if !inline.is_empty() {
                Some(inline.to_string())
            } else {
                *i += 1;
                args.get(*i).cloned()
            }
        };
        match a {
            "--help" => return common::help(ctx.stdout, "Usage: ps [-e|-A|aux] [-f] [-p PIDLIST] [-C NAME] [-o FORMAT] [--no-headers]\nReport a snapshot of the current processes.\nFORMAT fields: pid ppid comm cmd args command user uid nlwp thcount.\n"),
            "--version" | "-V" => return common::version(ctx.stdout, "ps"),
            "--no-headers" | "--no-heading" | "h" => headers = false,
            _ if a.starts_with("-o") || a.starts_with("--format") || a == "o" => {
                let inline = a.strip_prefix("-o").or_else(|| a.strip_prefix("--format=")).unwrap_or("");
                let inline = if a == "--format" || a == "o" { "" } else { inline };
                let Some(v) = take(&mut i, inline) else {
                    common::err(ctx.stderr, "ps", "option requires an argument -- 'o'");
                    return 1;
                };
                for f in v.split([',', ' ']).filter(|s| !s.is_empty()) {
                    match f.split_once('=') {
                        Some((k, h)) => fields.push((k.to_string(), Some(h.to_string()))),
                        None => fields.push((f.to_string(), None)),
                    }
                }
            }
            _ if a.starts_with("-p") || a.starts_with("--pid") || a == "p" => {
                let inline = a.strip_prefix("-p").or_else(|| a.strip_prefix("--pid=")).unwrap_or("");
                let inline = if a == "--pid" || a == "p" { "" } else { inline };
                let Some(v) = take(&mut i, inline) else {
                    common::err(ctx.stderr, "ps", "option requires an argument -- 'p'");
                    return 1;
                };
                for x in v.split([',', ' ']).filter(|s| !s.is_empty()) {
                    match x.parse::<u32>() {
                        Ok(n) => pids.push(n),
                        Err(_) => {
                            common::err(ctx.stderr, "ps", format!("process ID list syntax error: {x}"));
                            return 1;
                        }
                    }
                }
            }
            _ if a.starts_with("-C") => {
                let Some(v) = take(&mut i, &a[2..]) else {
                    common::err(ctx.stderr, "ps", "option requires an argument -- 'C'");
                    return 1;
                };
                names.extend(v.split(',').map(|s| s.to_ascii_lowercase()));
            }
            _ if a.starts_with('-') => {
                for c in a[1..].chars() {
                    match c {
                        'e' | 'A' => all = true,
                        'a' | 'x' | 'N' => {}
                        'f' | 'l' | 'F' => full = true,
                        'w' | 'H' | 'j' | 'L' | 'T' | 'M' | 'y' => {}
                        _ => {
                            common::err(ctx.stderr, "ps", format!("unsupported option (BSD syntax) -- '{c}'"));
                            return 1;
                        }
                    }
                }
            }
            _ => {
                // BSD-style option word ("aux", "ax", "u").
                for c in a.chars() {
                    match c {
                        'u' | 'v' | 'l' => bsd = true,
                        'a' | 'x' | 'e' | 'w' | 'f' | 'r' | 'c' => {}
                        _ => {
                            common::err(ctx.stderr, "ps", format!("unsupported option (BSD syntax) -- '{c}'"));
                            return 1;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    if all {
        // (Every process, and these too.)
        pids.clear();
        names.clear();
    }
    if fields.is_empty() {
        let f: &[&str] = if bsd {
            &["user", "pid", "ppid", "nlwp", "command"]
        } else if full {
            &["uid", "pid", "ppid", "nlwp", "cmd"]
        } else {
            &["pid", "ppid", "cmd"]
        };
        fields = f.iter().map(|s| (s.to_string(), None)).collect();
    }
    for (f, _) in &fields {
        if !matches!(f.as_str(), "pid" | "ppid" | "comm" | "cmd" | "args" | "command" | "ucmd" | "user" | "uid" | "euser" | "ruser" | "nlwp" | "thcount") {
            common::err(ctx.stderr, "ps", format!("unknown user-defined format specifier \"{f}\""));
            return 1;
        }
    }
    let mut procs = win::processes();
    procs.retain(|p| p.pid != 0);
    if !pids.is_empty() {
        procs.retain(|p| pids.contains(&p.pid));
    }
    if !names.is_empty() {
        procs.retain(|p| {
            let l = p.exe.to_ascii_lowercase();
            names.iter().any(|n| l == *n || l.strip_suffix(".exe") == Some(n.as_str()))
        });
    }
    procs.sort_by_key(|p| p.pid);
    let user = win::user_name();
    let header = |f: &str| -> &'static str {
        match f {
            "pid" => "PID",
            "ppid" => "PPID",
            "comm" | "ucmd" => "COMMAND",
            "cmd" => "CMD",
            "args" | "command" => "COMMAND",
            "user" | "euser" | "ruser" => "USER",
            "uid" => "UID",
            _ => "NLWP",
        }
    };
    let cell = |f: &str, p: &win::ProcInfo| -> String {
        match f {
            "pid" => p.pid.to_string(),
            "ppid" => p.ppid.to_string(),
            "user" | "euser" | "ruser" | "uid" => user.to_string(),
            "nlwp" | "thcount" => p.threads.to_string(),
            _ => p.exe.clone(),
        }
    };
    let right = |f: &str| matches!(f, "pid" | "ppid" | "nlwp" | "thcount");
    let mut rows: Vec<Vec<String>> = Vec::new();
    if headers && fields.iter().any(|(_, h)| h.as_deref() != Some("")) {
        rows.push(fields.iter().map(|(f, h)| h.clone().unwrap_or_else(|| header(f).to_string())).collect());
    }
    for p in &procs {
        rows.push(fields.iter().map(|(f, _)| cell(f, p)).collect());
    }
    let n = fields.len();
    let mut widths = vec![0usize; n];
    for r in &rows {
        for (k, c) in r.iter().enumerate() {
            widths[k] = widths[k].max(c.chars().count());
        }
    }
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    for r in &rows {
        let mut line = String::new();
        for (k, c) in r.iter().enumerate() {
            if k > 0 {
                line.push(' ');
            }
            let w = widths[k];
            if k + 1 == n && !right(&fields[k].0) {
                line.push_str(c);
            } else if right(&fields[k].0) {
                line.push_str(&format!("{c:>w$}"));
            } else {
                line.push_str(&format!("{c:<w$}"));
            }
        }
        let _ = writeln!(out, "{}", line.trim_end());
    }
    let status = if procs.is_empty() { 1 } else { 0 };
    match out.flush() {
        Ok(()) => status,
        Err(e) => common::write_failed(ctx.stderr, "ps", &e),
    }
}

// ---------------------------------------------------------------------------
// tty / stty / clear / sync
// ---------------------------------------------------------------------------

/// `tty [-s]`
pub fn tty(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("silent", HasArg::No, 's'), lo("quiet", HasArg::No, 's')];
    let (opts, _) = match simple_opts(args, ctx, "tty", "s", L, "Usage: tty [OPTION]...\nPrint the file name of the terminal connected to standard input.\n\n  -s, --silent, --quiet   print nothing, only return an exit status\n") {
        Ok(x) => x,
        Err(c) => return if c == 1 { 2 } else { c },
    };
    let silent = !opts.is_empty();
    if ctx.stdin_tty {
        if silent { 0 } else { emit(ctx, "tty", "/dev/tty\n", 0) }
    } else if silent {
        1
    } else {
        emit(ctx, "tty", "not a tty\n", 1)
    }
}

/// `stty [size | -a | SETTING...]` — only `size` is meaningful on Windows.
pub fn stty(args: &[String], ctx: &mut Ctx) -> i32 {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: stty [SETTING]...\n  or:  stty -a\nPrint or change terminal characteristics.\nOnly 'size' (and printing) is implemented; other settings are accepted and ignored.\n"),
        Some("--version") => return common::version(ctx.stdout, "stty"),
        _ => {}
    }
    if !ctx.stdin_tty {
        common::err(ctx.stderr, "stty", "'standard input': Inappropriate ioctl for device");
        return 1;
    }
    let (cols, rows) = crate::extra::console_size().unwrap_or((80, 24));
    let ops: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
    match ops.as_slice() {
        ["size"] => emit(ctx, "stty", &format!("{rows} {cols}\n"), 0),
        [] | ["-a"] | ["--all"] | ["-g"] => emit(ctx, "stty", &format!("speed 38400 baud; rows {rows}; columns {cols}; line = 0;\n"), 0),
        _ => 0,
    }
}

/// `sync [-d|-f] [FILE]...`
pub fn sync(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("data", HasArg::No, 'd'), lo("file-system", HasArg::No, 'f')];
    let (_, ops) = match simple_opts(args, ctx, "sync", "df", L, "Usage: sync [OPTION] [FILE]...\nSynchronize cached writes to persistent storage.\n") {
        Ok(x) => x,
        Err(c) => return c,
    };
    let mut status = 0;
    for o in &ops {
        let p = ctx.path(o);
        let r = std::fs::OpenOptions::new().write(true).open(&p).and_then(|f| f.sync_all());
        if let Err(e) = r {
            if !(e.kind() == std::io::ErrorKind::PermissionDenied && p.is_dir()) {
                common::err(ctx.stderr, "sync", format!("error syncing {}: {}", squote(o), qcore::strerror(&e)));
                status = 1;
            }
        }
    }
    status
}

// ---------------------------------------------------------------------------
// sleep / usleep / timeout
// ---------------------------------------------------------------------------

/// Parse `NUMBER[smhd]` (or `inf`). Returns seconds.
pub fn parse_duration(s: &str) -> Option<f64> {
    let t = s.trim();
    let (num, mult) = match t.char_indices().last() {
        Some((i, 's')) => (&t[..i], 1.0),
        Some((i, 'm')) => (&t[..i], 60.0),
        Some((i, 'h')) => (&t[..i], 3600.0),
        Some((i, 'd')) => (&t[..i], 86400.0),
        _ => (t, 1.0),
    };
    let l = num.to_ascii_lowercase();
    let v = if l == "inf" || l == "infinity" {
        f64::INFINITY
    } else {
        if num.is_empty() || !num.bytes().all(|c| c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' || c == b'+' || c == b'-') {
            return None;
        }
        num.parse::<f64>().ok()?
    };
    if v.is_nan() || v < 0.0 {
        return None;
    }
    Some(v * mult)
}

fn to_duration(secs: f64) -> Option<Duration> {
    if secs.is_infinite() || secs > 1e15 { None } else { Some(Duration::from_secs_f64(secs)) }
}

fn sleep_for(secs: f64) -> i32 {
    match to_duration(secs) {
        Some(d) => {
            if common::sleep_interruptible(d) {
                0
            } else {
                130
            }
        }
        None => loop {
            if !common::sleep_interruptible(Duration::from_secs(86400)) {
                return 130;
            }
        },
    }
}

/// `sleep NUMBER[SUFFIX]...`
pub fn sleep(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut g = Getopt::new(args, "", &[]);
    g.numbers_are_operands = true;
    while let Some(r) = g.next() {
        match r {
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: sleep NUMBER[SUFFIX]...\nPause for NUMBER seconds.  SUFFIX may be 's' for seconds (the default),\n'm' for minutes, 'h' for hours or 'd' for days.  NUMBER may be a\nfloating-point number or 'inf'.  Given two or more arguments, pause for\nthe amount of time specified by the sum of their values.\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "sleep"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "sleep", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "sleep", "missing operand");
        return 1;
    }
    let mut total = 0.0;
    let mut bad = false;
    for o in &ops {
        match parse_duration(o) {
            Some(v) => total += v,
            None => {
                common::err(ctx.stderr, "sleep", format!("invalid time interval {}", squote(o)));
                bad = true;
            }
        }
    }
    if bad {
        let _ = writeln!(ctx.stderr, "Try 'sleep --help' for more information.");
        return 1;
    }
    sleep_for(total)
}

/// `usleep [MICROSECONDS]`
pub fn usleep(args: &[String], ctx: &mut Ctx) -> i32 {
    let us = match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: usleep [MICROSECONDS]\nSleep some number of microseconds (default 1).\n"),
        Some("--version") => return common::version(ctx.stdout, "usleep"),
        Some(s) => match s.parse::<u64>() {
            Ok(n) => n,
            Err(_) => {
                common::err(ctx.stderr, "usleep", format!("invalid number {}", squote(s)));
                return 1;
            }
        },
        None => 1,
    };
    if common::sleep_interruptible(Duration::from_micros(us)) { 0 } else { 130 }
}

/// `timeout [OPTION] DURATION COMMAND [ARG]...`
pub fn timeout(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("kill-after", HasArg::Req, 'k'),
        lo("signal", HasArg::Req, 's'),
        lo("preserve-status", HasArg::No, 'p'),
        lo("foreground", HasArg::No, 'f'),
        lo("verbose", HasArg::No, 'v'),
    ];
    let mut g = Getopt::new(args, "+k:s:pfv", L);
    let (mut preserve, mut verbose, mut only_it) = (false, false, false);
    let mut sig = 15;
    let mut kill_after = None;
    while let Some(r) = g.next() {
        match r {
            Ok(('s', v)) => match v.as_deref().and_then(signal_number) {
                Some(n) => sig = n,
                None => {
                    common::err(ctx.stderr, "timeout", format!("{}: invalid signal", v.unwrap_or_default()));
                    return 125;
                }
            },
            Ok(('k', v)) => {
                let Some(secs) = v.as_deref().and_then(parse_duration) else {
                    common::err(ctx.stderr, "timeout", format!("invalid time interval {}", squote(&v.unwrap_or_default())));
                    return 125;
                };
                kill_after = if secs == 0.0 { None } else { to_duration(secs) };
            }
            Ok(('p', _)) => preserve = true,
            Ok(('v', _)) => verbose = true,
            Ok(('f', _)) => only_it = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: timeout [OPTION] DURATION COMMAND [ARG]...\nStart COMMAND, and kill it if still running after DURATION.\n\n      --preserve-status  exit with the same status as COMMAND, even when the command times out\n      --foreground       don't end what COMMAND has started, only COMMAND\n  -k, --kill-after=DURATION  also send KILL if COMMAND is still running\n                           this long after the initial signal was sent\n  -s, --signal=SIGNAL    the signal to send on timeout (default TERM)\n  -v, --verbose          diagnose to stderr any signal sent upon timeout\n\nIf the command times out, and --preserve-status is not set, then exit with status 124,\nor 137 if it was sent KILL.\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "timeout"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "timeout", e);
                return 125;
            }
        }
    }
    let ops = g.operands();
    if ops.len() < 2 {
        common::usage_err(ctx.stderr, "timeout", if ops.is_empty() { "missing operand".to_string() } else { format!("missing operand after {}", squote(&ops[0])) });
        return 125;
    }
    let Some(secs) = parse_duration(&ops[0]) else {
        common::err(ctx.stderr, "timeout", format!("invalid time interval {}", squote(&ops[0])));
        let _ = writeln!(ctx.stderr, "Try 'timeout --help' for more information.");
        return 125;
    };
    let _ = ctx.stdout.flush();
    let opts = qcore::RunOpts { timeout: if secs == 0.0 { None } else { to_duration(secs) }, signal: sig as u32, kill_after, only_it, ..Default::default() };
    let st = ctx.host.run(&ops[1..], &opts);
    let sent = opts.sent.get() as i32;
    if sent == 0 {
        return st;
    }
    if verbose {
        for s in if sent == sig { vec![sig] } else { vec![sig, sent] } {
            common::err(ctx.stderr, "timeout", format!("sending signal {} to command {}", signal_name(s).unwrap_or("TERM"), squote(&ops[1])));
        }
    }
    match sent {
        9 => 137,
        _ if preserve => st,
        _ => 124,
    }
}

// ---------------------------------------------------------------------------
// nice / nohup / env / printenv
// ---------------------------------------------------------------------------

/// `nice [-n ADJ | -ADJ] [COMMAND [ARG]...]`
pub fn nice(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut i = 1;
    let mut adj: Option<String> = None;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        } else if a == "--help" {
            return common::help(ctx.stdout, "Usage: nice [OPTION] [COMMAND [ARG]...]\nRun COMMAND with an adjusted niceness.  With no COMMAND, print the current niceness.\n\n  -n, --adjustment=N   add integer N to the niceness (default 10)\n\nPriorities are not changed on Windows; COMMAND is run normally.\n");
        } else if a == "--version" {
            return common::version(ctx.stdout, "nice");
        } else if a == "-n" || a == "--adjustment" {
            adj = args.get(i + 1).cloned();
            if adj.is_none() {
                common::usage_err(ctx.stderr, "nice", "option requires an argument -- 'n'");
                return 125;
            }
            i += 2;
        } else if let Some(v) = a.strip_prefix("--adjustment=").or_else(|| a.strip_prefix("-n").filter(|s| !s.is_empty())) {
            adj = Some(v.to_string());
            i += 1;
        } else if a.len() > 1 && a.starts_with('-') && a[1..].trim_start_matches(['-', '+']).bytes().all(|c| c.is_ascii_digit()) && a.len() > 1 {
            adj = Some(a[1..].to_string());
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            common::usage_err(ctx.stderr, "nice", format!("invalid option -- '{}'", &a[1..2]));
            return 125;
        } else {
            break;
        }
    }
    if let Some(a) = &adj {
        if a.trim().parse::<i64>().is_err() {
            common::err(ctx.stderr, "nice", format!("invalid adjustment {}", squote(a)));
            return 125;
        }
    }
    let cmd = &args[i.min(args.len())..];
    if cmd.is_empty() {
        if adj.is_some() {
            common::usage_err(ctx.stderr, "nice", "a command must be given with an adjustment");
            return 125;
        }
        return emit(ctx, "nice", "0\n", 0);
    }
    let _ = ctx.stdout.flush();
    ctx.host.run(cmd, &qcore::RunOpts::default())
}

/// `nohup COMMAND [ARG]...`
pub fn nohup(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut i = 1;
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: nohup COMMAND [ARG]...\nRun COMMAND, ignoring hangup signals.\n"),
        Some("--version") => return common::version(ctx.stdout, "nohup"),
        Some("--") => i = 2,
        _ => {}
    }
    let cmd = &args[i.min(args.len())..];
    if cmd.is_empty() {
        common::usage_err(ctx.stderr, "nohup", "missing operand");
        return 125;
    }
    if ctx.stdin_tty {
        common::err(ctx.stderr, "nohup", "ignoring input");
    }
    let _ = ctx.stdout.flush();
    ctx.host.run(cmd, &qcore::RunOpts { stdin_null: ctx.stdin_tty, ..Default::default() })
}

/// Split a `-S` string like a (very) small shell: whitespace separation,
/// single/double quotes, backslash escapes, `${VAR}` expansion.
fn split_s(s: &str, env: &[(String, String)]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            '\'' => {
                have = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return Err("no terminating quote in -S string".into()),
                    }
                }
            }
            '"' => {
                have = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => cur.push('\n'),
                            Some('t') => cur.push('\t'),
                            Some(x) => cur.push(x),
                            None => return Err("invalid backslash at end of string in -S".into()),
                        },
                        Some(x) => cur.push(x),
                        None => return Err("no terminating quote in -S string".into()),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('_') => {
                    have = true;
                    cur.push(' ')
                }
                Some('n') => cur.push('\n'),
                Some('t') => cur.push('\t'),
                Some('c') => break,
                Some(x) => {
                    have = true;
                    cur.push(x)
                }
                None => return Err("invalid backslash at end of string in -S".into()),
            },
            '#' if !have => break,
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(x) => name.push(x),
                        None => return Err("only ${VARNAME} expansion is supported".into()),
                    }
                }
                have = true;
                if let Some((_, v)) = env.iter().find(|(k, _)| *k == name) {
                    cur.push_str(v);
                }
            }
            x => {
                have = true;
                cur.push(x)
            }
        }
    }
    if have {
        out.push(cur);
    }
    Ok(out)
}

/// `env [-i] [-0] [-u NAME] [-C DIR] [-S STRING] [NAME=VALUE]... [COMMAND [ARG]...]`
pub fn env(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("ignore-environment", HasArg::No, 'i'),
        lo("null", HasArg::No, '0'),
        lo("unset", HasArg::Req, 'u'),
        lo("chdir", HasArg::Req, 'C'),
        lo("split-string", HasArg::Req, 'S'),
        lo("debug", HasArg::No, 'v'),
    ];
    let mut ignore = false;
    let mut zero = false;
    let mut unset: Vec<String> = Vec::new();
    let mut chdir: Option<String> = None;
    let mut split: Vec<String> = Vec::new();
    let mut g = Getopt::new(args, "+i0u:C:S:v", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('i', _)) => ignore = true,
            Ok(('0', _)) => zero = true,
            Ok(('u', v)) => unset.push(v.unwrap_or_default()),
            Ok(('C', v)) => chdir = v,
            Ok(('S', v)) => match split_s(&v.unwrap_or_default(), ctx.env) {
                Ok(mut w) => split.append(&mut w),
                Err(e) => {
                    common::err(ctx.stderr, "env", e);
                    return 125;
                }
            },
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: env [OPTION]... [-] [NAME=VALUE]... [COMMAND [ARG]...]\nSet each NAME to VALUE in the environment and run COMMAND.\n\n  -i, --ignore-environment  start with an empty environment\n  -0, --null           end each output line with NUL, not newline\n  -u, --unset=NAME     remove variable from the environment\n  -C, --chdir=DIR      change working directory to DIR\n  -S, --split-string=S  process and split S into separate arguments\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "env"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "env", e);
                return 125;
            }
        }
    }
    let mut ops = g.operands();
    if ops.first().map(|s| s.as_str()) == Some("-") {
        ignore = true;
        ops.remove(0);
    }
    if !split.is_empty() {
        split.append(&mut ops);
        ops = split;
    }
    let mut envv: Vec<(String, String)> = if ignore { Vec::new() } else { ctx.env.to_vec() };
    for u in &unset {
        if u.is_empty() || u.contains('=') {
            common::err(ctx.stderr, "env", format!("cannot unset {}: Invalid argument", squote(u)));
            return 125;
        }
        envv.retain(|(k, _)| !k.eq_ignore_ascii_case(u));
    }
    let mut k = 0;
    while k < ops.len() {
        match ops[k].split_once('=') {
            Some((n, v)) if !n.is_empty() => {
                envv.retain(|(x, _)| !x.eq_ignore_ascii_case(n));
                envv.push((n.to_string(), v.to_string()));
                k += 1;
            }
            _ => break,
        }
    }
    let cmd = &ops[k..];
    if cmd.is_empty() {
        if chdir.is_some() {
            common::usage_err(ctx.stderr, "env", "must specify command with --chdir (-C)");
            return 125;
        }
        let mut s = String::new();
        for (n, v) in &envv {
            s.push_str(&format!("{n}={v}{}", if zero { '\0' } else { '\n' }));
        }
        return emit(ctx, "env", &s, 0);
    }
    if zero {
        common::usage_err(ctx.stderr, "env", "cannot specify --null (-0) with command");
        return 125;
    }
    let cwd: Option<PathBuf> = match &chdir {
        Some(d) => {
            let p = ctx.path(d);
            if !p.is_dir() {
                common::err(ctx.stderr, "env", format!("cannot change directory to {}: No such file or directory", squote(d)));
                return 125;
            }
            Some(p)
        }
        None => None,
    };
    let _ = ctx.stdout.flush();
    ctx.host.run(cmd, &qcore::RunOpts { env: Some(envv), cwd, ..Default::default() })
}

const PRINTENV_L: &[LongOpt] = &[lo("null", HasArg::No, '0')];

/// `printenv [-0] [VARIABLE]...`
pub fn printenv(args: &[String], ctx: &mut Ctx) -> i32 {
    let (opts, ops) = match simple_opts(args, ctx, "printenv", "0", PRINTENV_L, "Usage: printenv [OPTION]... [VARIABLE]...\nPrint the values of the specified environment VARIABLE(s).\nIf no VARIABLE is specified, print name and value pairs for them all.\n\n  -0, --null     end each output line with NUL, not newline\n") {
        Ok(x) => x,
        Err(c) => return if c == 1 { 2 } else { c },
    };
    let end = if opts.is_empty() { '\n' } else { '\0' };
    let mut s = String::new();
    let mut status = 0;
    if ops.is_empty() {
        for (n, v) in ctx.env {
            s.push_str(&format!("{n}={v}{end}"));
        }
    } else {
        for o in &ops {
            match ctx.env.iter().find(|(k, _)| k == o).or_else(|| ctx.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(o))) {
                Some((_, v)) if !o.contains('=') => s.push_str(&format!("{v}{end}")),
                _ => status = 1,
            }
        }
    }
    emit(ctx, "printenv", &s, status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{RecHost, run, run_full};

    #[test]
    fn ps_options_together() {
        let words = |a: &[&str]| ps_words(&std::iter::once("ps").chain(a.iter().copied()).map(str::to_string).collect::<Vec<_>>())[1..].join(" ");
        assert_eq!(words(&["-eo", "pid=,args="]), "-e -o pid=,args=");
        assert_eq!(words(&["-eopid="]), "-e -opid=");
        assert_eq!(words(&["axo", "comm"]), "ax -o comm");
        assert_eq!(words(&["-fp", "12", "-C", "cmd"]), "-f -p 12 -C cmd");
        assert_eq!(words(&["-ef"]), "-ef");
        assert_eq!(words(&["aux", "--no-headers", "--pid=3"]), "aux --no-headers --pid=3");
        let me = std::process::id().to_string();
        assert_eq!(run(ps, &["ps", "-o", "pid=", "-p", &me], b"").1.trim(), me);
        let all = run(ps, &["ps", "-eo", "pid,args"], b"");
        assert!(all.0 == 0 && all.1.lines().count() > 5, "{}", all.1);
    }

    #[test]
    fn info_applets() {
        let (c, o, _) = run(uname, &["uname"], b"");
        assert_eq!(c, 0);
        assert!(o.starts_with("MINGW64_NT-") && o.ends_with('\n'), "{o}");
        let (_, o, _) = run(uname, &["uname", "-a"], b"");
        assert!(o.starts_with("MINGW64_NT-") && o.trim_end().ends_with(" Windows"), "{o}");
        assert_eq!(run(uname, &["uname", "-m"], b"").1, "x86_64\n");
        assert_eq!(run(arch, &["arch"], b"").1, "x86_64\n");
        let user = win::user_name();
        assert_eq!(run(whoami, &["whoami"], b"").1, format!("{user}\n"));
        assert_eq!(run(id, &["id"], b"").1, format!("uid=1000({user}) gid=1000({user}) groups=1000({user})\n"));
        assert_eq!(run(id, &["id", "-u"], b"").1, "1000\n");
        assert_eq!(run(id, &["id", "-un"], b"").1, format!("{user}\n"));
        assert_eq!(run(id, &["id", "nobody_zz"], b"").0, 1);
        assert_eq!(run(groups, &["groups"], b"").1, format!("{user}\n"));
        let n: usize = run(nproc, &["nproc"], b"").1.trim().parse().unwrap();
        assert!(n >= 1);
        let tmp = std::env::temp_dir();
        let r = run_full(nproc, &["nproc"], b"", &tmp, &[("OMP_NUM_THREADS", "3")], &qcore::NullHost);
        assert_eq!(r.out(), "3\n");
        assert_eq!(run(nproc, &["nproc", "--ignore=100000"], b"").1, "1\n");
        assert!(!run(hostname, &["hostname"], b"").1.trim().is_empty());
        assert_eq!(run(getconf, &["getconf", "PAGESIZE"], b"").1, "4096\n");
        assert_eq!(run(getconf, &["getconf", "ARG_MAX"], b"").1, "32767\n");
        assert_eq!(run(getconf, &["getconf", "BOGUS"], b"").0, 1);
        assert_eq!(run(tty, &["tty"], b""), (1, "not a tty\n".into(), String::new()));
        assert_eq!(run(tty, &["tty", "-s"], b"").0, 1);
        assert_eq!(run(stty, &["stty", "size"], b"").0, 1);
        assert_eq!(run(crate::extra::clear, &["clear"], b"").1, "\x1b[H\x1b[2J\x1b[3J");
        assert_eq!(run(crate::extra::clear, &["clear", "-x"], b"").1, "\x1b[H\x1b[2J");
        let r = run_full(printenv, &["printenv", "A", "Z"], b"", &tmp, &[("A", "1"), ("B", "2")], &qcore::NullHost);
        assert_eq!((r.code, r.out().as_str()), (1, "1\n"));
        let r = run_full(printenv, &["printenv"], b"", &tmp, &[("A", "1"), ("B", "2")], &qcore::NullHost);
        assert_eq!(r.out(), "A=1\nB=2\n");
    }

    #[test]
    fn kill_and_ps() {
        assert_eq!(run(kill, &["kill", "-l", "9"], b"").1, "KILL\n");
        assert_eq!(run(kill, &["kill", "-l", "TERM", "137"], b"").1, "15\nKILL\n");
        assert!(run(kill, &["kill", "-l"], b"").1.starts_with("HUP\nINT\n"));
        assert!(run(kill, &["kill", "-L"], b"").1.contains(" 9 KILL\n"));
        let (c, _, e) = run(kill, &["kill", "4294967295"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("(4294967295) - No such process"), "{e}");
        assert_eq!(run(kill, &["kill", "-BOGUS", "1"], b"").0, 1);
        assert_eq!(run(kill, &["kill"], b"").0, 1);
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().to_string();
        let me = std::process::id().to_string();
        let r = run(ps, &["ps", "-o", "pid=,comm=", "-p", &pid], b"");
        assert_eq!(r.1.split_whitespace().next(), Some(pid.as_str()), "{}", r.1);
        assert!(r.1.to_ascii_lowercase().contains("ping"), "{}", r.1);
        assert_eq!(r.1.lines().count(), 1);
        let r = run(ps, &["ps", "-p", &me], b"");
        assert!(r.1.starts_with("PID") || r.1.trim_start().starts_with("PID"), "{}", r.1);
        assert!(r.1.contains(&me));
        assert_eq!(run(ps, &["ps", "-o", "bogus"], b"").0, 1);
        assert!(run(ps, &["ps", "aux"], b"").1.lines().count() > 3);
        assert_eq!(run(kill, &["kill", "-0", &pid], b"").0, 0);
        assert_eq!(run(kill, &["kill", "-9", &pid], b"").0, 0);
        let st = child.wait().unwrap();
        assert_eq!(st.code(), Some(137));
    }

    #[test]
    fn sleep_timeout_env() {
        assert_eq!(parse_duration("1.5m"), Some(90.0));
        assert_eq!(parse_duration("2d"), Some(172800.0));
        assert_eq!(parse_duration("x"), None);
        assert_eq!(parse_duration("inf"), Some(f64::INFINITY));
        let t0 = std::time::Instant::now();
        assert_eq!(run(sleep, &["sleep", "0.05", "0.05s"], b"").0, 0);
        assert!(t0.elapsed() >= Duration::from_millis(95));
        let (c, _, e) = run(sleep, &["sleep", "1x"], b"");
        assert_eq!(c, 1);
        assert!(e.starts_with("sleep: invalid time interval '1x'\n"));
        assert_eq!(run(sleep, &["sleep"], b"").0, 1);
        assert_eq!(run(usleep, &["usleep", "10"], b"").0, 0);
        let tmp = std::env::temp_dir();
        let h = RecHost::default();
        let r = run_full(timeout, &["timeout", "2.5", "cmd", "-x"], b"", &tmp, &[], &h);
        assert_eq!(r.code, 0);
        {
            let runs = h.runs.lock().unwrap();
            assert_eq!(runs[0].argv, vec!["cmd", "-x"]);
            assert_eq!(runs[0].timeout, Some(Duration::from_millis(2500)));
        }
        assert_eq!(run_full(timeout, &["timeout", "1", "false"], b"", &tmp, &[], &h).code, 1);
        assert_eq!(run_full(timeout, &["timeout", "1q", "x"], b"", &tmp, &[], &h).code, 125);
        assert_eq!(run_full(timeout, &["timeout", "1"], b"", &tmp, &[], &h).code, 125);
        let r = run_full(env, &["env", "-i", "A=1", "B=2"], b"", &tmp, &[("X", "y")], &h);
        assert_eq!(r.out(), "A=1\nB=2\n");
        let r = run_full(env, &["env", "-u", "X"], b"", &tmp, &[("X", "y"), ("Z", "1")], &h);
        assert_eq!(r.out(), "Z=1\n");
        let h = RecHost::default();
        let r = run_full(env, &["env", "-C", ".", "A=1", "prog", "arg"], b"", &tmp, &[("X", "y")], &h);
        assert_eq!(r.code, 0);
        {
            let runs = h.runs.lock().unwrap();
            assert_eq!(runs[0].argv, vec!["prog", "arg"]);
            assert_eq!(runs[0].env.as_ref().unwrap(), &vec![("X".to_string(), "y".to_string()), ("A".to_string(), "1".to_string())]);
            assert!(runs[0].cwd.is_some());
        }
        let h = RecHost::default();
        run_full(env, &["env", "-S", "a 'b c' \\_d ${X}", "e"], b"", &tmp, &[("X", "y")], &h);
        assert_eq!(h.runs.lock().unwrap()[0].argv, vec!["a", "b c", " d", "y", "e"]);
        assert_eq!(run_full(env, &["env", "-C", "nonexistent_zz", "x"], b"", &tmp, &[], &h).code, 125);
        assert_eq!(run_full(env, &["env", "--bogus"], b"", &tmp, &[], &h).code, 125);
        assert_eq!(run(nice, &["nice"], b"").1, "0\n");
        let h = RecHost::default();
        assert_eq!(run_full(nice, &["nice", "-n", "5", "false"], b"", &tmp, &[], &h).code, 1);
        assert_eq!(run_full(nice, &["nice", "-10", "x"], b"", &tmp, &[], &h).code, 0);
        assert_eq!(run_full(nice, &["nice", "-n", "q", "x"], b"", &tmp, &[], &h).code, 125);
        assert_eq!(run_full(nohup, &["nohup"], b"", &tmp, &[], &h).code, 125);
        assert_eq!(run_full(nohup, &["nohup", "false"], b"", &tmp, &[], &h).code, 1);
    }
}
