//! `patch` (GNU patch 2.7 compatible): unified, context and normal diffs,
//! git extended headers (new/deleted files, renames, copies), offsets and
//! fuzz, reversed-patch detection, rejects and backups.
//!
//! Lines match whether or not they end in CR, and added lines take the
//! file's line endings, so LF patches apply to CRLF checkouts.

use qcore::Ctx;
use std::path::Path;

#[derive(Clone, Debug)]
struct HLine {
    op: u8, // b' ', b'-', b'+'
    text: Vec<u8>,
    no_eol: bool,
}

#[derive(Clone, Debug, Default)]
struct Hunk {
    old_start: usize,
    old_len: usize,
    new_start: usize,
    new_len: usize,
    lines: Vec<HLine>,
}

#[derive(Clone, Debug, Default)]
struct FilePatch {
    old: Option<String>,
    new: Option<String>,
    index: Option<String>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copy_from: Option<String>,
    copy_to: Option<String>,
    git: bool,
    new_file: bool,
    deleted: bool,
    binary: bool,
    hunks: Vec<Hunk>,
    /// Input line of the first hunk header (for messages).
    first_hunk_line: usize,
    /// Text before the first hunk (shown when the file is not found).
    leading: Vec<String>,
}

struct Opts {
    strip: Option<usize>,
    reverse: bool,
    forward: bool,
    remove_empty: bool,
    backup: bool,
    backup_if_mismatch: bool,
    suffix: String,
    dry_run: bool,
    silent: bool,
    force: bool,
    batch: bool,
    fuzz: usize,
    ignore_ws: bool,
    output: Option<String>,
    reject_file: Option<String>,
    verbose: bool,
}

fn say(ctx: &mut Ctx, o: &Opts, s: &str) {
    if !o.silent {
        let _ = ctx.stdout.write_all(s.as_bytes());
    }
}

fn fatal(ctx: &mut Ctx, s: &str) -> i32 {
    let _ = ctx.stdout.flush();
    let _ = writeln!(ctx.stderr, "patch: **** {s}");
    2
}

const HELP: &str = "Usage: patch [OPTION]... [ORIGFILE [PATCHFILE]]

Input options:
  -p NUM  --strip=NUM  Strip NUM leading components from file names.
  -F LINES  --fuzz LINES  Set the fuzz factor to LINES for inexact matching.
  -l  --ignore-whitespace  Ignore white space changes between patch and input.
  -c  --context  -n  --normal  -u  --unified  Interpret the patch as that format.
  -N  --forward  Ignore patches that appear to be reversed or already applied.
  -R  --reverse  Assume patches were created with old and new files swapped.
  -i PATCHFILE  --input=PATCHFILE  Read patch from PATCHFILE instead of stdin.

Output options:
  -o FILE  --output=FILE  Output patched files to FILE.
  -r FILE  --reject-file=FILE  Output rejects to FILE.
  -E  --remove-empty-files  Remove output files that are empty after patching.
  --dry-run  Do not actually change any files; just print what would happen.

Backup and version control options:
  -b  --backup  Back up the original contents of each file.
  --backup-if-mismatch  Back up if the patch does not match exactly.
  --no-backup-if-mismatch  Back up mismatches only if otherwise requested.
  -z SUFFIX  --suffix=SUFFIX  Append SUFFIX to backup file names (default .orig).

Miscellaneous options:
  -t  --batch  Ask no questions; skip bad-Prereq patches; assume reversed.
  -f  --force  Like -t, but ignore bad-Prereq patches, and assume unreversed.
  -s  --quiet  --silent  Work silently unless an error occurs.
  --verbose  Output extra information about the work being done.
  -d DIR  --directory=DIR  Change the working directory to DIR first.
  --binary  Read and write data in binary mode.
  -v  --version  Output version info.
  --help  Output this help.
";

pub fn patch(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut o = Opts {
        strip: None,
        reverse: false,
        forward: false,
        remove_empty: false,
        backup: false,
        backup_if_mismatch: ctx.var("POSIXLY_CORRECT").is_none(),
        suffix: ctx.var("SIMPLE_BACKUP_SUFFIX").unwrap_or(".orig").to_string(),
        dry_run: false,
        silent: false,
        force: false,
        batch: false,
        fuzz: 2,
        ignore_ws: false,
        output: None,
        reject_file: None,
        verbose: false,
    };
    let mut input: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 1;
    let usage = |ctx: &mut Ctx, m: String| {
        let _ = writeln!(ctx.stderr, "patch: {m}");
        let _ = writeln!(ctx.stderr, "patch: Try 'patch --help' for more information.");
        2
    };
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if a == "--" {
            positional.extend(args[i..].iter().cloned());
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (long.to_string(), None),
            };
            let takes = matches!(name.as_str(), "strip" | "fuzz" | "input" | "output" | "reject-file" | "suffix" | "directory" | "prefix" | "basename-prefix" | "version-control" | "define" | "quoting-style" | "reject-format" | "get");
            let val = if takes && val.is_none() {
                if i < args.len() {
                    i += 1;
                    Some(args[i - 1].clone())
                } else {
                    return usage(ctx, format!("option '--{name}' requires an argument"));
                }
            } else {
                val
            };
            let v = val.unwrap_or_default();
            match name.as_str() {
                "strip" => match v.parse() {
                    Ok(n) => o.strip = Some(n),
                    Err(_) => return usage(ctx, format!("strip count {v} is not a number")),
                },
                "fuzz" => o.fuzz = v.parse().unwrap_or(2),
                "input" => input = Some(v),
                "output" => o.output = Some(v),
                "reject-file" => o.reject_file = Some(v),
                "suffix" => o.suffix = v,
                "directory" => dir = Some(v),
                "reverse" => o.reverse = true,
                "forward" => o.forward = true,
                "remove-empty-files" => o.remove_empty = true,
                "backup" => o.backup = true,
                "backup-if-mismatch" => o.backup_if_mismatch = true,
                "no-backup-if-mismatch" => o.backup_if_mismatch = false,
                "dry-run" => o.dry_run = true,
                "silent" | "quiet" => o.silent = true,
                "force" => o.force = true,
                "batch" => o.batch = true,
                "ignore-whitespace" => o.ignore_ws = true,
                "verbose" => o.verbose = true,
                "posix" => o.backup_if_mismatch = false,
                "context" | "normal" | "unified" | "ed" | "binary" | "set-utc" | "set-time" | "follow-symlinks" | "read-only" | "no-backup" | "merge" | "reject-format" | "get" | "version-control" | "quoting-style" | "prefix" | "basename-prefix" => {}
                "define" => return usage(ctx, "--define is not supported".into()),
                "help" => {
                    let _ = ctx.stdout.write_all(HELP.as_bytes());
                    return 0;
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "GNU patch 2.7.6 (qpsh)");
                    return 0;
                }
                _ => return usage(ctx, format!("unrecognized option '--{name}'")),
            }
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            let chars: Vec<char> = a[1..].chars().collect();
            let mut k = 0;
            while k < chars.len() {
                let c = chars[k];
                k += 1;
                let mut arg = |ctx: &mut Ctx| -> Result<String, i32> {
                    let r: String = chars[k..].iter().collect();
                    if !r.is_empty() {
                        k = chars.len();
                        return Ok(r);
                    }
                    if i < args.len() {
                        i += 1;
                        return Ok(args[i - 1].clone());
                    }
                    Err(usage(ctx, format!("option requires an argument -- '{c}'")))
                };
                match c {
                    'p' => {
                        let v = match arg(ctx) {
                            Ok(v) => v,
                            Err(c) => return c,
                        };
                        match v.parse() {
                            Ok(n) => o.strip = Some(n),
                            Err(_) => return usage(ctx, format!("strip count {v} is not a number")),
                        }
                    }
                    'F' => match arg(ctx) {
                        Ok(v) => o.fuzz = v.parse().unwrap_or(2),
                        Err(c) => return c,
                    },
                    'i' => match arg(ctx) {
                        Ok(v) => input = Some(v),
                        Err(c) => return c,
                    },
                    'o' => match arg(ctx) {
                        Ok(v) => o.output = Some(v),
                        Err(c) => return c,
                    },
                    'r' => match arg(ctx) {
                        Ok(v) => o.reject_file = Some(v),
                        Err(c) => return c,
                    },
                    'z' => match arg(ctx) {
                        Ok(v) => o.suffix = v,
                        Err(c) => return c,
                    },
                    'd' => match arg(ctx) {
                        Ok(v) => dir = Some(v),
                        Err(c) => return c,
                    },
                    'B' | 'V' | 'Y' | 'g' | 'D' => {
                        if let Err(c) = arg(ctx) {
                            return c;
                        }
                    }
                    'R' => o.reverse = true,
                    'N' => o.forward = true,
                    'E' => o.remove_empty = true,
                    'b' => o.backup = true,
                    's' => o.silent = true,
                    'f' => o.force = true,
                    't' => o.batch = true,
                    'l' => o.ignore_ws = true,
                    'c' | 'n' | 'u' | 'e' | 'Z' | 'T' | 'x' => {}
                    'v' => {
                        let _ = writeln!(ctx.stdout, "GNU patch 2.7.6 (qpsh)");
                        return 0;
                    }
                    _ => return usage(ctx, format!("invalid option -- '{c}'")),
                }
            }
            continue;
        }
        positional.push(a);
    }
    let mut cwd = ctx.cwd.to_path_buf();
    if let Some(d) = &dir {
        let p = qcore::resolve(&cwd, d);
        if !p.is_dir() {
            return fatal(ctx, &format!("Can't change to directory {d} : No such file or directory"));
        }
        cwd = p;
    }
    let orig_file = positional.first().cloned();
    if input.is_none() {
        input = positional.get(1).cloned();
    }
    let text = match &input {
        Some(f) if f != "-" => match std::fs::read(qcore::resolve(ctx.cwd, f)) {
            Ok(d) => d,
            Err(e) => return fatal(ctx, &format!("Can't open patch file {f} : {}", qcore::strerror(&e))),
        },
        _ => {
            let mut v = Vec::new();
            let _ = ctx.stdin.read_to_end(&mut v);
            v
        }
    };
    let (mut patches, stripped_cr) = parse(&text);
    if stripped_cr {
        say(ctx, &o, "(Stripping trailing CRs from patch; use --binary to disable.)\n");
    }
    if patches.is_empty() {
        if !text.is_empty() && !o.silent {
            let _ = writeln!(ctx.stderr, "patch: **** Only garbage was found in the patch input.");
            return 2;
        }
        return 0;
    }
    if let Some(f) = &orig_file {
        // An explicit file applies to the (first) patch.
        if let Some(p) = patches.first_mut() {
            p.old = Some(f.clone());
            p.new = Some(f.clone());
            p.index = None;
        }
        o.strip = Some(0);
    }
    let mut status = 0;
    let mut reject_all: Vec<u8> = Vec::new();
    for fp in &patches {
        let st = apply_file(ctx, &o, &cwd, fp, orig_file.is_some(), &mut reject_all);
        status = status.max(st);
        if st == 2 {
            break;
        }
    }
    if let (Some(r), false) = (&o.reject_file, reject_all.is_empty()) {
        let _ = std::fs::write(qcore::resolve(ctx.cwd, r), &reject_all);
    }
    status
}

// ------------------------------------------------------------ parsing

fn split_lines(text: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

fn name_of(s: &str) -> String {
    let s = s.trim_start();
    if let Some(q) = s.strip_prefix('"') {
        // C-quoted (git).
        let mut out = Vec::new();
        let mut it = q.bytes().peekable();
        while let Some(c) = it.next() {
            match c {
                b'"' => break,
                b'\\' => match it.next() {
                    Some(b'n') => out.push(b'\n'),
                    Some(b't') => out.push(b'\t'),
                    Some(b'\\') => out.push(b'\\'),
                    Some(b'"') => out.push(b'"'),
                    Some(d @ b'0'..=b'7') => {
                        let mut v = (d - b'0') as u32;
                        for _ in 0..2 {
                            if let Some(&n @ b'0'..=b'7') = it.peek() {
                                v = v * 8 + (n - b'0') as u32;
                                it.next();
                            }
                        }
                        out.push(v as u8);
                    }
                    Some(o) => out.push(o),
                    None => {}
                },
                _ => out.push(c),
            }
        }
        return String::from_utf8_lossy(&out).into_owned();
    }
    let end = s.find('\t').unwrap_or_else(|| {
        // "name  2024-01-01 ..." without a tab: cut before the date.
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b' ' && b.get(i + 1).is_some_and(|c| c.is_ascii_digit() || *c == b' ') {
                let rest = s[i..].trim_start();
                if rest.len() >= 4 && rest.as_bytes()[..4].iter().all(|c| c.is_ascii_digit()) {
                    return i;
                }
            }
            i += 1;
        }
        s.trim_end().len()
    });
    s[..end].to_string()
}

fn parse_range(s: &str) -> Option<(usize, usize)> {
    match s.split_once(',') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

/// Parse all file patches. Returns them and whether CRs were stripped.
fn parse(text: &[u8]) -> (Vec<FilePatch>, bool) {
    let raw = split_lines(text);
    // A patch whose lines all end in CR: strip them.
    let crlf = !raw.is_empty() && raw.iter().filter(|l| !l.is_empty()).all(|l| l.ends_with(b"\r"));
    let lines: Vec<&[u8]> = raw.iter().map(|l| if crlf { &l[..l.len() - 1] } else { *l }).collect();
    let s = |l: &[u8]| String::from_utf8_lossy(l).into_owned();
    let mut out: Vec<FilePatch> = Vec::new();
    let mut cur: Option<FilePatch> = None;
    let mut leading: Vec<String> = Vec::new();
    let mut i = 0;
    let push = |out: &mut Vec<FilePatch>, cur: &mut Option<FilePatch>| {
        if let Some(fp) = cur.take() {
            if !fp.hunks.is_empty() || fp.rename_from.is_some() || fp.copy_from.is_some() || fp.new_file || fp.deleted || fp.binary {
                out.push(fp);
            }
        }
    };
    while i < lines.len() {
        let l = lines[i];
        let ls = s(l);
        if let Some(rest) = ls.strip_prefix("diff --git ") {
            push(&mut out, &mut cur);
            let mut fp = FilePatch { git: true, leading: std::mem::take(&mut leading), ..Default::default() };
            // "a/x b/y": split at " b/" when unquoted.
            if let Some(pos) = rest.find(" b/") {
                fp.old = Some(rest[..pos].to_string());
                fp.new = Some(rest[pos + 1..].to_string());
            }
            fp.leading.push(ls.clone());
            cur = Some(fp);
            i += 1;
            continue;
        }
        if let Some(fp) = cur.as_mut().filter(|f| f.git && f.hunks.is_empty()) {
            let mut handled = true;
            if let Some(r) = ls.strip_prefix("rename from ") {
                fp.rename_from = Some(r.to_string());
            } else if let Some(r) = ls.strip_prefix("rename to ") {
                fp.rename_to = Some(r.to_string());
            } else if let Some(r) = ls.strip_prefix("copy from ") {
                fp.copy_from = Some(r.to_string());
            } else if let Some(r) = ls.strip_prefix("copy to ") {
                fp.copy_to = Some(r.to_string());
            } else if ls.starts_with("new file mode") {
                fp.new_file = true;
            } else if ls.starts_with("deleted file mode") {
                fp.deleted = true;
            } else if ls.starts_with("GIT binary patch") || (ls.starts_with("Binary files ") && ls.ends_with(" differ")) {
                fp.binary = true;
            } else if ls.starts_with("old mode") || ls.starts_with("new mode") || ls.starts_with("similarity index") || ls.starts_with("dissimilarity index") || ls.starts_with("index ") {
            } else {
                handled = false;
            }
            if handled {
                fp.leading.push(ls.clone());
                i += 1;
                continue;
            }
        }
        // Unified.
        if ls.starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with(b"+++ ") {
            let starts_hunk = lines.get(i + 2).is_some_and(|n| n.starts_with(b"@@ "));
            if starts_hunk || cur.as_ref().is_none_or(|c| !c.git) {
                let reuse = cur.as_ref().is_some_and(|c| c.git && c.hunks.is_empty());
                if !reuse {
                    push(&mut out, &mut cur);
                    cur = Some(FilePatch { leading: std::mem::take(&mut leading), ..Default::default() });
                }
                let fp = cur.as_mut().unwrap();
                fp.old = Some(name_of(&ls[4..]));
                fp.new = Some(name_of(&s(&lines[i + 1][4..])));
                fp.leading.push(ls.clone());
                fp.leading.push(s(lines[i + 1]));
                i += 2;
                continue;
            }
        }
        if ls.starts_with("@@ -") {
            if let Some(fp) = cur.as_mut() {
                let hdr = &ls[3..];
                let end = hdr.find(" @@").unwrap_or(hdr.len());
                let mut parts = hdr[..end].split_whitespace();
                let old = parts.next().and_then(|p| parse_range(p.trim_start_matches('-')));
                let new = parts.next().and_then(|p| parse_range(p.trim_start_matches('+')));
                if let (Some((os, ol)), Some((ns, nl))) = (old, new) {
                    if fp.hunks.is_empty() {
                        fp.first_hunk_line = i + 1;
                    }
                    let mut h = Hunk { old_start: os, old_len: ol, new_start: ns, new_len: nl, ..Default::default() };
                    let (mut oc, mut nc) = (0usize, 0usize);
                    i += 1;
                    while i < lines.len() && (oc < ol || nc < nl) {
                        let b = lines[i];
                        let (op, t) = match b.first() {
                            Some(b' ') => (b' ', &b[1..]),
                            Some(b'-') => (b'-', &b[1..]),
                            Some(b'+') => (b'+', &b[1..]),
                            Some(b'\\') => {
                                if let Some(last) = h.lines.last_mut() {
                                    last.no_eol = true;
                                }
                                i += 1;
                                continue;
                            }
                            None => (b' ', &b[..0]),
                            _ => break,
                        };
                        match op {
                            b' ' => {
                                oc += 1;
                                nc += 1;
                            }
                            b'-' => oc += 1,
                            _ => nc += 1,
                        }
                        h.lines.push(HLine { op, text: t.to_vec(), no_eol: false });
                        i += 1;
                    }
                    if i < lines.len() && lines[i].starts_with(b"\\") {
                        if let Some(last) = h.lines.last_mut() {
                            last.no_eol = true;
                        }
                        i += 1;
                    }
                    fp.hunks.push(h);
                    continue;
                }
            }
        }
        // Context.
        if ls.starts_with("*** ") && i + 1 < lines.len() && lines[i + 1].starts_with(b"--- ") && lines.get(i + 2).is_some_and(|n| n.starts_with(b"***************")) {
            push(&mut out, &mut cur);
            cur = Some(FilePatch { old: Some(name_of(&ls[4..])), new: Some(name_of(&s(&lines[i + 1][4..]))), leading: std::mem::take(&mut leading), ..Default::default() });
            i += 2;
            continue;
        }
        if ls.starts_with("***************") {
            if let Some(fp) = cur.as_mut() {
                i += 1;
                if let Some(h) = parse_context_hunk(&lines, &mut i) {
                    if fp.hunks.is_empty() {
                        fp.first_hunk_line = i;
                    }
                    fp.hunks.push(h);
                }
                continue;
            }
        }
        // Normal diff command.
        if let Some(h) = parse_normal(&lines, &mut i) {
            if cur.is_none() {
                cur = Some(FilePatch { leading: std::mem::take(&mut leading), first_hunk_line: i, ..Default::default() });
            }
            cur.as_mut().unwrap().hunks.push(h);
            continue;
        }
        if ls.starts_with("Index: ") {
            push(&mut out, &mut cur);
            leading.push(ls.clone());
            let mut fp = FilePatch { index: Some(ls[7..].trim().to_string()), leading: std::mem::take(&mut leading), ..Default::default() };
            fp.leading.pop();
            fp.leading.push(ls.clone());
            cur = Some(fp);
            i += 1;
            continue;
        }
        if cur.as_ref().is_some_and(|c| !c.hunks.is_empty()) && !ls.starts_with(' ') {
            push(&mut out, &mut cur);
        }
        leading.push(ls);
        i += 1;
    }
    push(&mut out, &mut cur);
    (out, crlf)
}

fn parse_context_hunk(lines: &[&[u8]], i: &mut usize) -> Option<Hunk> {
    let s = |l: &[u8]| String::from_utf8_lossy(l).into_owned();
    let hdr = s(lines.get(*i)?);
    let r = hdr.strip_prefix("*** ")?.trim_end_matches(" ****").trim();
    let (os, oe) = match r.split_once(',') {
        Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
        None => {
            let a = r.parse::<usize>().ok()?;
            (a, a)
        }
    };
    *i += 1;
    let mut old: Vec<(u8, Vec<u8>)> = Vec::new();
    while *i < lines.len() && !lines[*i].starts_with(b"--- ") {
        let l = lines[*i];
        if l.starts_with(b"\\") {
            *i += 1;
            continue;
        }
        if l.len() >= 2 {
            old.push((l[0], l[2..].to_vec()));
        } else {
            old.push((b' ', Vec::new()));
        }
        *i += 1;
    }
    let nh = s(lines.get(*i)?);
    let r = nh.strip_prefix("--- ")?.trim_end_matches(" ----").trim();
    let (ns, ne) = match r.split_once(',') {
        Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
        None => {
            let a = r.parse::<usize>().ok()?;
            (a, a)
        }
    };
    *i += 1;
    let mut new: Vec<(u8, Vec<u8>)> = Vec::new();
    while *i < lines.len() {
        let l = lines[*i];
        if l.starts_with(b"***************") || l.starts_with(b"*** ") || l.starts_with(b"diff ") || l.starts_with(b"Index: ") {
            break;
        }
        if l.starts_with(b"\\") {
            *i += 1;
            continue;
        }
        if l.len() >= 2 && matches!(l[0], b' ' | b'+' | b'!' | b'-') && l[1] == b' ' {
            new.push((l[0], l[2..].to_vec()));
        } else if l.is_empty() {
            new.push((b' ', Vec::new()));
        } else {
            break;
        }
        *i += 1;
    }
    let old_len = if oe >= os && os > 0 { oe - os + 1 } else { 0 };
    let new_len = if ne >= ns && ns > 0 { ne - ns + 1 } else { 0 };
    // One side may be omitted when it is all context.
    if old.is_empty() && old_len > 0 {
        old = new.iter().filter(|(c, _)| *c == b' ').cloned().collect();
    }
    if new.is_empty() && new_len > 0 {
        new = old.iter().filter(|(c, _)| *c == b' ').cloned().collect();
    }
    // Merge the two sides into unified operations.
    let mut h = Hunk { old_start: os, old_len, new_start: ns, new_len, ..Default::default() };
    let (mut a, mut b) = (0usize, 0usize);
    while a < old.len() || b < new.len() {
        match (old.get(a), new.get(b)) {
            (Some((b' ', t)), Some((b' ', _))) => {
                h.lines.push(HLine { op: b' ', text: t.clone(), no_eol: false });
                a += 1;
                b += 1;
            }
            (Some((b'-', t)), _) => {
                h.lines.push(HLine { op: b'-', text: t.clone(), no_eol: false });
                a += 1;
            }
            (_, Some((b'+', t))) => {
                h.lines.push(HLine { op: b'+', text: t.clone(), no_eol: false });
                b += 1;
            }
            (Some((b'!', _)), _) | (_, Some((b'!', _))) => {
                while let Some((b'!', t)) = old.get(a) {
                    h.lines.push(HLine { op: b'-', text: t.clone(), no_eol: false });
                    a += 1;
                }
                while let Some((b'!', t)) = new.get(b) {
                    h.lines.push(HLine { op: b'+', text: t.clone(), no_eol: false });
                    b += 1;
                }
            }
            (Some((_, t)), None) => {
                h.lines.push(HLine { op: b' ', text: t.clone(), no_eol: false });
                a += 1;
            }
            (None, Some((_, t))) => {
                h.lines.push(HLine { op: b' ', text: t.clone(), no_eol: false });
                b += 1;
            }
            (Some((_, t)), Some(_)) => {
                h.lines.push(HLine { op: b' ', text: t.clone(), no_eol: false });
                a += 1;
                b += 1;
            }
            (None, None) => break,
        }
    }
    Some(h)
}

fn parse_normal(lines: &[&[u8]], i: &mut usize) -> Option<Hunk> {
    let l = std::str::from_utf8(lines.get(*i)?).ok()?;
    let p = l.find(['a', 'c', 'd'])?;
    let (left, cmd, right) = (&l[..p], l.as_bytes()[p], &l[p + 1..]);
    let num = |s: &str| -> Option<(usize, usize)> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit() || c == b',') {
            return None;
        }
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => {
                let a = s.parse().ok()?;
                Some((a, a))
            }
        }
    };
    let (l1, l2) = num(left)?;
    let (r1, r2) = num(right)?;
    *i += 1;
    let mut h = Hunk::default();
    match cmd {
        b'a' => {
            h.old_start = l1;
            h.old_len = 0;
            h.new_start = r1;
            h.new_len = r2 - r1 + 1;
        }
        b'd' => {
            h.old_start = l1;
            h.old_len = l2 - l1 + 1;
            h.new_start = r1;
            h.new_len = 0;
        }
        _ => {
            h.old_start = l1;
            h.old_len = l2 - l1 + 1;
            h.new_start = r1;
            h.new_len = r2 - r1 + 1;
        }
    }
    while *i < lines.len() {
        let b = lines[*i];
        if b.starts_with(b"< ") || b == b"<" {
            h.lines.push(HLine { op: b'-', text: b.get(2..).unwrap_or(&[]).to_vec(), no_eol: false });
        } else if b.starts_with(b"> ") || b == b">" {
            h.lines.push(HLine { op: b'+', text: b.get(2..).unwrap_or(&[]).to_vec(), no_eol: false });
        } else if b == b"---" {
        } else if b.starts_with(b"\\") {
            if let Some(last) = h.lines.last_mut() {
                last.no_eol = true;
            }
        } else {
            break;
        }
        *i += 1;
    }
    Some(h)
}

// ------------------------------------------------------------ applying

/// A file line: content (without the line ending) and its ending.
#[derive(Clone)]
struct FLine {
    text: Vec<u8>,
    end: &'static [u8],
}

fn file_lines(d: &[u8]) -> Vec<FLine> {
    let mut v = Vec::new();
    let mut start = 0;
    for (i, &b) in d.iter().enumerate() {
        if b == b'\n' {
            let (t, e): (&[u8], &'static [u8]) = if i > start && d[i - 1] == b'\r' { (&d[start..i - 1], b"\r\n") } else { (&d[start..i], b"\n") };
            v.push(FLine { text: t.to_vec(), end: e });
            start = i + 1;
        }
    }
    if start < d.len() {
        v.push(FLine { text: d[start..].to_vec(), end: b"" });
    }
    v
}

fn eq_line(a: &[u8], b: &[u8], ws: bool) -> bool {
    let a = a.strip_suffix(b"\r").unwrap_or(a);
    let b = b.strip_suffix(b"\r").unwrap_or(b);
    if !ws {
        return a == b;
    }
    let norm = |x: &[u8]| -> Vec<u8> {
        let mut o = Vec::new();
        let mut sp = false;
        for &c in x {
            if c == b' ' || c == b'\t' {
                sp = true;
            } else {
                if sp && !o.is_empty() {
                    o.push(b' ');
                }
                sp = false;
                o.push(c);
            }
        }
        o
    };
    norm(a) == norm(b)
}

struct Placed {
    /// Where the hunk's (fuzz-trimmed) old lines start in the file.
    at: usize,
    pre: usize,
    suf: usize,
    fuzz: usize,
}

/// Find `h` in `f` at or after `min`, near `expect`.
fn locate(f: &[FLine], h: &Hunk, expect: isize, min: usize, max_fuzz: usize, ws: bool) -> Option<Placed> {
    let old: Vec<&HLine> = h.lines.iter().filter(|l| l.op != b'+').collect();
    let lead = h.lines.iter().take_while(|l| l.op == b' ').count();
    let trail = h.lines.iter().rev().take_while(|l| l.op == b' ').count();
    for fuzz in 0..=max_fuzz {
        let pre = fuzz.min(lead);
        let suf = fuzz.min(trail);
        if fuzz > 0 && pre == 0 && suf == 0 {
            break;
        }
        let pat = &old[pre.min(old.len())..old.len() - suf.min(old.len() - pre.min(old.len()))];
        let n = pat.len();
        if n > f.len() {
            continue;
        }
        let matches = |at: usize| at >= min && at + n <= f.len() && pat.iter().zip(&f[at..at + n]).all(|(p, l)| eq_line(&p.text, &l.text, ws));
        // A hunk without old lines (pure addition) goes where it says.
        if n == 0 {
            let at = (expect + pre as isize).clamp(min as isize, f.len() as isize) as usize;
            return Some(Placed { at, pre, suf, fuzz });
        }
        let e = (expect + pre as isize).max(0) as usize;
        let max_off = f.len().max(e) + 1;
        for off in 0..max_off {
            let fwd = e + off;
            if fwd + n <= f.len() && matches(fwd) {
                return Some(Placed { at: fwd, pre, suf, fuzz });
            }
            if off > 0 && off <= e && matches(e - off) {
                return Some(Placed { at: e - off, pre, suf, fuzz });
            }
            if fwd + n > f.len() && off > e {
                break;
            }
        }
    }
    None
}

fn reversed(h: &Hunk) -> Hunk {
    let mut r = h.clone();
    std::mem::swap(&mut r.old_start, &mut r.new_start);
    std::mem::swap(&mut r.old_len, &mut r.new_len);
    for l in r.lines.iter_mut() {
        l.op = match l.op {
            b'-' => b'+',
            b'+' => b'-',
            o => o,
        };
    }
    r
}

fn strip_name(name: &str, strip: Option<usize>) -> Option<String> {
    if name == "/dev/null" {
        return None;
    }
    let n = name.trim();
    match strip {
        None => Some(n.rsplit('/').next().unwrap_or(n).to_string()),
        Some(k) => {
            let comps: Vec<&str> = n.split('/').collect();
            if k >= comps.len() {
                return None;
            }
            // Leading "/" counts as a component, like GNU patch.
            Some(comps[k..].join("/"))
        }
    }
}

fn plural(n: usize, w: &str) -> String {
    if n == 1 { format!("{n} {w}") } else { format!("{n} {w}s") }
}

fn unified_reject(name: &str, hunks: &[&Hunk]) -> Vec<u8> {
    let mut r = format!("--- {name}\n+++ {name}\n").into_bytes();
    for h in hunks {
        r.extend_from_slice(format!("@@ -{},{} +{},{} @@\n", h.old_start, h.old_len, h.new_start, h.new_len).as_bytes());
        for l in &h.lines {
            r.push(l.op);
            r.extend_from_slice(&l.text);
            r.push(b'\n');
            if l.no_eol {
                r.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
    }
    r
}

fn apply_file(ctx: &mut Ctx, o: &Opts, cwd: &Path, fp: &FilePatch, explicit: bool, reject_all: &mut Vec<u8>) -> i32 {
    let strip = if fp.git && o.strip.is_none() { Some(1) } else { o.strip };
    let old_n = fp.old.as_deref().and_then(|n| strip_name(n, strip));
    let new_n = fp.new.as_deref().and_then(|n| strip_name(n, strip));
    let creating = fp.new_file || fp.old.as_deref() == Some("/dev/null");
    let deleting = fp.deleted || fp.new.as_deref() == Some("/dev/null");
    let exists = |n: &str| qcore::resolve(cwd, n).is_file();
    // Renames and copies (git).
    let git_from = fp.rename_from.clone().or(fp.copy_from.clone());
    let git_to = fp.rename_to.clone().or(fp.copy_to.clone());
    let target: Option<String> = if explicit {
        old_n.clone()
    } else if let (Some(f), Some(_)) = (&git_from, &git_to) {
        Some(f.clone())
    } else if creating {
        new_n.clone()
    } else {
        // The first candidate that exists, fewest components first.
        let mut c: Vec<String> = [old_n.clone(), new_n.clone(), fp.index.as_deref().and_then(|n| strip_name(n, strip))].into_iter().flatten().filter(|n| exists(n)).collect();
        c.sort_by_key(|n| (n.matches('/').count(), n.rsplit('/').next().map(|b| b.len()).unwrap_or(0), n.len()));
        c.into_iter().next()
    };
    let Some(target) = target else {
        let line = fp.first_hunk_line;
        let mut m = format!("can't find file to patch at input line {line}\n");
        if fp.old.as_deref().is_some_and(|n| n.contains('/')) || fp.new.as_deref().is_some_and(|n| n.contains('/')) {
            m.push_str("Perhaps you used the wrong -p or --strip option?\n");
        }
        m.push_str("The text leading up to this was:\n--------------------------\n");
        for l in &fp.leading {
            m.push_str(&format!("|{l}\n"));
        }
        m.push_str("--------------------------\nFile to patch: \nSkip this patch? [y] \nSkipping patch.\n");
        m.push_str(&format!("{} ignored\n", if fp.hunks.len() == 1 { "1 out of 1 hunk".to_string() } else { format!("{} out of {} hunks", fp.hunks.len(), fp.hunks.len()) }));
        say(ctx, o, &m);
        return 1;
    };
    if fp.binary {
        say(ctx, o, &format!("File {target}: git binary diffs are not supported\n"));
        return 1;
    }
    let dest_name = o.output.clone().unwrap_or_else(|| git_to.clone().unwrap_or_else(|| if creating { target.clone() } else { target.clone() }));
    let path = qcore::resolve(cwd, &target);
    let shown = if let (Some(f), Some(t)) = (&fp.rename_from, &fp.rename_to) {
        format!("{t} (renamed from {f})")
    } else if let (Some(f), Some(t)) = (&fp.copy_from, &fp.copy_to) {
        format!("{t} (copied from {f})")
    } else {
        dest_name.clone()
    };
    say(ctx, o, &format!("{} file {shown}\n", if o.dry_run { "checking" } else { "patching" }));
    let original = if path.is_file() { std::fs::read(&path).unwrap_or_default() } else { Vec::new() };
    if creating && path.is_file() && !original.is_empty() && !fp.hunks.is_empty() {
        // GNU: the patch would create a file that exists: likely applied.
        let applied = locate(&file_lines(&original), &reversed(&fp.hunks[0]), 0, 0, 0, o.ignore_ws).is_some();
        if applied || o.forward {
            say(ctx, o, "The next patch would create the file which already exists!  Skipping patch.\n");
            say(ctx, o, &format!("{} ignored\n", if fp.hunks.len() == 1 { "1 out of 1 hunk".to_string() } else { format!("{} out of {} hunks", fp.hunks.len(), fp.hunks.len()) }));
            return 1;
        }
    }
    let mut lines = file_lines(&original);
    // Line endings for added lines: the file's majority.
    let crlf = lines.iter().filter(|l| l.end == b"\r\n").count() * 2 > lines.len() && !lines.is_empty();
    let nl: &'static [u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut hunks: Vec<Hunk> = if o.reverse { fp.hunks.iter().map(reversed).collect() } else { fp.hunks.clone() };
    let mut status = 0;
    let mut failed: Vec<usize> = Vec::new();
    let mut ignored_all = false;
    let mut mismatch = false;
    let mut offset: isize = 0;
    let mut min = 0usize;
    let mut placements: Vec<Option<Placed>> = Vec::new();
    let mut k = 0;
    let mut reverse_checked = false;
    while k < hunks.len() {
        let h = &hunks[k];
        let expect = h.old_start as isize - if h.old_len == 0 { 0 } else { 1 } + offset;
        let found = locate(&lines, h, expect, min, o.fuzz, o.ignore_ws);
        if found.is_none() && !reverse_checked && k == 0 {
            reverse_checked = true;
            if locate(&lines, &reversed(h), (reversed(h).old_start as isize - 1).max(0), 0, 0, o.ignore_ws).is_some() && !h.lines.iter().all(|l| l.op == b' ') {
                let what = if o.reverse { "Unreversed" } else { "Reversed" };
                if o.forward {
                    say(ctx, o, &format!("{what} (or previously applied) patch detected!  Skipping patch.\n"));
                    ignored_all = true;
                    break;
                } else if o.batch || o.force {
                    let assume = if o.force && !o.batch { "Ignoring" } else { "Assuming" };
                    say(ctx, o, &format!("{what} (or previously applied) patch detected!  {assume} -R.\n"));
                    if assume == "Assuming" {
                        hunks = hunks.iter().map(reversed).collect();
                        continue;
                    }
                } else {
                    say(ctx, o, &format!("{what} (or previously applied) patch detected!  Assume -R? [n] \nApply anyway? [n] \nSkipping patch.\n"));
                    ignored_all = true;
                    break;
                }
            }
        }
        match found {
            Some(p) => {
                let start = p.at.saturating_sub(p.pre);
                let stated = h.old_start as isize - if h.old_len == 0 { 0 } else { 1 };
                let off = start as isize - stated;
                // Where the hunk lands in the new file.
                let shown_at = start as isize + 1 + net_change(&hunks[..k], &placements);
                let mut msg = String::new();
                if p.fuzz > 0 || off != 0 {
                    mismatch = true;
                    msg = format!("Hunk #{} succeeded at {shown_at}", k + 1);
                    if p.fuzz > 0 {
                        msg.push_str(&format!(" with fuzz {}", p.fuzz));
                    }
                    if off != 0 {
                        msg.push_str(&format!(" (offset {off} {})", if off.abs() == 1 { "line" } else { "lines" }));
                    }
                    msg.push_str(".\n");
                } else if o.verbose {
                    msg = format!("Hunk #{} succeeded at {shown_at}.\n", k + 1);
                }
                say(ctx, o, &msg);
                offset = off;
                let old_count = h.lines.iter().filter(|l| l.op != b'+').count();
                min = start + old_count - p.suf.min(old_count);
                placements.push(Some(p));
            }
            None => {
                let stated = h.old_start;
                say(ctx, o, &format!("Hunk #{} FAILED at {}.\n", k + 1, stated));
                failed.push(k);
                mismatch = true;
                placements.push(None);
            }
        }
        k += 1;
    }
    let rej_name = format!("{dest_name}.rej");
    if ignored_all {
        let n = hunks.len();
        let rej: Vec<&Hunk> = fp.hunks.iter().collect();
        if !o.dry_run && o.reject_file.is_none() {
            let _ = std::fs::write(qcore::resolve(cwd, &rej_name), unified_reject(&dest_name, &rej));
        } else if o.reject_file.is_some() {
            reject_all.extend_from_slice(&unified_reject(&dest_name, &rej));
        }
        say(ctx, o, &format!("{} ignored -- saving rejects to file {}\n", if n == 1 { "1 out of 1 hunk".to_string() } else { format!("{n} out of {n} hunks") }, o.reject_file.clone().unwrap_or(rej_name)));
        return 1;
    }
    // Build the result.
    let mut out: Vec<FLine> = Vec::with_capacity(lines.len() + 16);
    let mut pos = 0usize;
    for (h, p) in hunks.iter().zip(&placements) {
        let Some(p) = p else { continue };
        let old_count = h.lines.iter().filter(|l| l.op != b'+').count();
        let start = p.at.saturating_sub(p.pre);
        let end = start + old_count;
        out.extend_from_slice(&lines[pos.min(lines.len())..start.min(lines.len())]);
        // Context comes from the file (fuzzed lines included, and with the
        // file's line endings); deleted lines go; added lines come in.
        let mut fi = start;
        for l in &h.lines {
            match l.op {
                b' ' => {
                    if fi < lines.len() {
                        out.push(lines[fi].clone());
                    }
                    fi += 1;
                }
                b'-' => fi += 1,
                _ => {
                    let end: &'static [u8] = if l.no_eol { b"" } else { nl };
                    out.push(FLine { text: l.text.clone(), end });
                }
            }
        }
        pos = end.min(lines.len());
    }
    out.extend_from_slice(&lines[pos.min(lines.len())..]);
    // A line that was last but gained a successor needs an ending.
    for idx in 0..out.len().saturating_sub(1) {
        if out[idx].end.is_empty() {
            out[idx].end = nl;
        }
    }
    let mut result: Vec<u8> = Vec::with_capacity(original.len() + 256);
    for l in &out {
        result.extend_from_slice(&l.text);
        result.extend_from_slice(l.end);
    }
    lines.clear();
    if !failed.is_empty() {
        status = 1;
        let n = hunks.len();
        let rej: Vec<&Hunk> = failed.iter().map(|&i| &fp.hunks[i]).collect();
        if !o.dry_run && o.reject_file.is_none() {
            let _ = std::fs::write(qcore::resolve(cwd, &rej_name), unified_reject(&dest_name, &rej));
        } else if o.reject_file.is_some() {
            reject_all.extend_from_slice(&unified_reject(&dest_name, &rej));
        }
        say(ctx, o, &format!("{} out of {} FAILED -- saving rejects to file {}\n", failed.len(), plural(n, "hunk"), o.reject_file.clone().unwrap_or(rej_name)));
    }
    if o.dry_run {
        return status;
    }
    // Backups: on request, or when the patch did not match exactly.
    if (o.backup || (o.backup_if_mismatch && mismatch)) && path.is_file() {
        let b = qcore::resolve(cwd, &format!("{target}{}", o.suffix));
        if !b.exists() {
            let _ = std::fs::copy(&path, &b);
        }
    }
    let dest = qcore::resolve(cwd, &dest_name);
    let remove = (deleting && result.is_empty()) || (o.remove_empty && result.is_empty() && !creating);
    if remove {
        if let Err(e) = std::fs::remove_file(&path) {
            if path.exists() {
                return fatal(ctx, &format!("Can't remove file {target} : {}", qcore::strerror(&e)));
            }
        }
        prune_dirs(cwd, &path);
        return status;
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = write_atomic(&dest, &result) {
        return fatal(ctx, &format!("Can't create file {dest_name} : {}", qcore::strerror(&e)));
    }
    if fp.rename_from.is_some() && dest != path {
        let _ = std::fs::remove_file(&path);
    }
    status
}

/// Lines added minus removed by earlier applied hunks.
fn net_change(prev: &[Hunk], placements: &[Option<Placed>]) -> isize {
    let mut d = 0isize;
    for (h, p) in prev.iter().zip(placements) {
        if p.is_some() {
            let add = h.lines.iter().filter(|l| l.op == b'+').count() as isize;
            let del = h.lines.iter().filter(|l| l.op == b'-').count() as isize;
            d += add - del;
        }
    }
    d
}

fn write_atomic(dest: &Path, data: &[u8]) -> std::io::Result<()> {
    // Keep a read-only file read-only, but writable for the update.
    let ro = std::fs::metadata(dest).map(|m| m.permissions().readonly()).unwrap_or(false);
    if ro {
        let mut p = std::fs::metadata(dest)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(dest, p)?;
    }
    let tmp = dest.with_extension(format!("{}.qpshtmp", dest.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()));
    std::fs::write(&tmp, data)?;
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(dest, data).map_err(|_| e)?;
    }
    if ro {
        let mut p = std::fs::metadata(dest)?.permissions();
        p.set_readonly(true);
        let _ = std::fs::set_permissions(dest, p);
    }
    Ok(())
}

/// Remove directories left empty by a deleted file (as git apply does).
fn prune_dirs(cwd: &Path, file: &Path) {
    let mut d = file.parent();
    while let Some(dir) = d {
        if dir == cwd || !dir.starts_with(cwd) {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        d = dir.parent();
    }
}
