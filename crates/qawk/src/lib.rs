//! qawk — POSIX awk with the gawk extensions real scripts use.
//!
//! * Program text is parsed into a tree with variables resolved to slots
//!   (globals in a vector, function locals in a frame); scalar/array kinds
//!   are inferred statically.
//! * Records are read through a large buffer; fields are split lazily and
//!   kept as byte ranges until assigned.
//! * Strings are byte strings. `length`, `substr`, `index`, `match`
//!   (RSTART/RLENGTH), `%c` and `printf` widths are character based for
//!   valid UTF-8 text and byte based otherwise (like gawk in a UTF-8
//!   locale).
//! * `for (k in a)` iterates in insertion order (or as requested by
//!   `PROCINFO["sorted_in"]`).

mod array;
mod ast;
mod builtins;
mod format;
mod interp;
mod io;
mod lexer;
mod parser;
mod regex;
mod time;
mod util;
mod value;

use qcore::Ctx;

pub type Applet = fn(&[String], &mut Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[("awk", awk_main), ("gawk", awk_main), ("nawk", awk_main), ("mawk", awk_main)];

pub const VERSION: &str = "5.3.0";

/// `name=value` operand?
pub(crate) fn split_assignment(arg: &[u8]) -> Option<(String, &[u8])> {
    let eq = arg.iter().position(|&c| c == b'=')?;
    let name = &arg[..eq];
    if name.is_empty() || !(name[0].is_ascii_alphabetic() || name[0] == b'_') {
        return None;
    }
    if !name.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_') {
        return None;
    }
    Some((String::from_utf8_lossy(name).into_owned(), &arg[eq + 1..]))
}

fn usage(ctx: &mut Ctx) -> i32 {
    let _ = writeln!(ctx.stderr, "usage: awk [-F fs][-v var=value][-f progfile | 'prog'][file ...]");
    2
}

/// Entry point: `args[0]` is the applet name.
pub fn awk_main(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut fs: Option<String> = None;
    let mut assigns: Vec<String> = Vec::new();
    let mut progfiles: Vec<String> = Vec::new();
    let mut sources: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if a == "-" || !a.starts_with('-') {
            break;
        }
        let take = |i: &mut usize, rest: &str, opt: &str, ctx: &mut Ctx| -> Option<String> {
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
            *i += 1;
            match args.get(*i) {
                Some(v) => Some(v.clone()),
                None => {
                    let _ = writeln!(ctx.stderr, "awk: option requires an argument -- {opt}");
                    None
                }
            }
        };
        if let Some(long) = a.strip_prefix("--") {
            let (k, v) = match long.find('=') {
                Some(p) => (&long[..p], Some(long[p + 1..].to_string())),
                None => (long, None),
            };
            let val = |i: &mut usize| v.clone().or_else(|| {
                *i += 1;
                args.get(*i).cloned()
            });
            match k {
                "version" => {
                    let _ = writeln!(ctx.stdout, "GNU Awk {VERSION} (qawk, compatible)");
                    let _ = ctx.stdout.flush();
                    return 0;
                }
                "help" | "usage" => {
                    let _ = writeln!(ctx.stdout, "usage: awk [-F fs][-v var=value][-f progfile | 'prog'][file ...]");
                    return 0;
                }
                "field-separator" => match val(&mut i) {
                    Some(v) => fs = Some(v),
                    None => return usage(ctx),
                },
                "assign" => match val(&mut i) {
                    Some(v) => assigns.push(v),
                    None => return usage(ctx),
                },
                "file" => match val(&mut i) {
                    Some(v) => progfiles.push(v),
                    None => return usage(ctx),
                },
                "source" => match val(&mut i) {
                    Some(v) => sources.push(v),
                    None => return usage(ctx),
                },
                "posix" | "traditional" | "compat" | "re-interval" | "lint" | "characters-as-bytes" | "sandbox"
                | "use-lc-numeric" | "non-decimal-data" | "optimize" | "no-optimize" => {}
                _ => {
                    let _ = writeln!(ctx.stderr, "awk: unknown option --{k}");
                    return usage(ctx);
                }
            }
            i += 1;
            continue;
        }
        let opt = &a[1..2];
        let rest = &a[2..];
        match opt {
            "F" => match take(&mut i, rest, "F", ctx) {
                Some(v) => fs = Some(v),
                None => return usage(ctx),
            },
            "v" => match take(&mut i, rest, "v", ctx) {
                Some(v) => assigns.push(v),
                None => return usage(ctx),
            },
            "f" => match take(&mut i, rest, "f", ctx) {
                Some(v) => progfiles.push(v),
                None => return usage(ctx),
            },
            "e" => match take(&mut i, rest, "e", ctx) {
                Some(v) => sources.push(v),
                None => return usage(ctx),
            },
            "V" => {
                let _ = writeln!(ctx.stdout, "GNU Awk {VERSION} (qawk, compatible)");
                let _ = ctx.stdout.flush();
                return 0;
            }
            "W" => {
                // -W option (mawk/gawk style): accept version, ignore others
                let v = take(&mut i, rest, "W", ctx).unwrap_or_default();
                if v.starts_with("version") || v == "v" {
                    let _ = writeln!(ctx.stdout, "GNU Awk {VERSION} (qawk, compatible)");
                    let _ = ctx.stdout.flush();
                    return 0;
                }
            }
            "b" | "c" | "P" | "r" | "O" | "S" | "s" | "N" | "t" | "M" => {}
            _ => {
                let _ = writeln!(ctx.stderr, "awk: unknown option -{opt}");
                return usage(ctx);
            }
        }
        i += 1;
    }

    let mut src: Vec<u8> = Vec::new();
    for pf in &progfiles {
        let r = if pf == "-" || pf == "/dev/stdin" {
            let mut v = Vec::new();
            ctx.stdin.read_to_end(&mut v).map(|_| v)
        } else {
            std::fs::read(ctx.path(pf))
        };
        match r {
            Ok(v) => {
                // A UTF-8 byte order mark (Windows editors) isn't program text.
                src.extend_from_slice(v.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&v));
                src.push(b'\n');
            }
            Err(e) => {
                let _ = writeln!(ctx.stderr, "awk: can't open file {pf}: {}", qcore::strerror(&e));
                return 2;
            }
        }
    }
    for s in &sources {
        src.extend_from_slice(s.as_bytes());
        src.push(b'\n');
    }
    if progfiles.is_empty() && sources.is_empty() {
        match args.get(i) {
            Some(p) => {
                src.extend_from_slice(p.as_bytes());
                i += 1;
            }
            None => return usage(ctx),
        }
    }
    let operands = &args[i.min(args.len())..];

    let prog = match parser::parse(&src) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "awk: {e}");
            return 2;
        }
    };

    let mut it = interp::Interp::new(&prog, ctx);
    // ARGV / ARGC
    {
        let mut argv = it.ga[ast::ARGV as usize].borrow_mut();
        argv.set(b"0", value::Value::str(b"awk"));
        for (k, a) in operands.iter().enumerate() {
            let mut key = Vec::new();
            value::push_i64(&mut key, k as i64 + 1);
            argv.set(&key, value::Value::strnum(a.as_bytes()));
        }
    }
    it.g[ast::ARGC as usize] = value::Value::Num(operands.len() as f64 + 1.0);
    if let Some(f) = fs {
        let f = if f == "t" { "\t".to_string() } else { f };
        let v = lexer::unescape(f.as_bytes());
        it.g[ast::FS as usize] = value::Value::str(&v);
        if it.special_set(ast::FS).is_err() {
            let msg = std::mem::take(&mut it.err);
            let _ = writeln!(it.ctx.stderr, "awk: {msg}");
            return 2;
        }
    }
    for a in &assigns {
        match split_assignment(a.as_bytes()) {
            Some((name, val)) => {
                if it.cmdline_assign(&name, val).is_err() {
                    let msg = std::mem::take(&mut it.err);
                    let _ = writeln!(it.ctx.stderr, "awk: {msg}");
                    return 2;
                }
            }
            None => {
                let _ = writeln!(it.ctx.stderr, "awk: invalid -v argument: {a}");
                return 2;
            }
        }
    }
    it.run()
}
