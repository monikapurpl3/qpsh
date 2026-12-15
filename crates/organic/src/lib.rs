//! organic: one view over the native, MSVC-compatible library ecosystems
//! (vcpkg, conda-forge via conda or pixi, explicit prefixes), so that
//! `./configure`, CMake, make and compilers find libraries without setup.
//!
//! This crate provides the `organic` command, a pkgconf-compatible
//! `pkg-config`, and the prefix detection qpsh uses to set PATH, INCLUDE,
//! LIB, PKG_CONFIG_PATH and CMAKE_PREFIX_PATH when you enter a project.

pub mod archive;
pub mod bzip2;
pub mod conda;
pub mod install;
pub mod net;
pub mod pc;
pub mod prefix;
pub mod project;
pub mod value;
pub mod zstd;

pub use prefix::{detect, entries, prepend, remove, Kind, Prefix};

use std::io::Write;
use std::path::Path;

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[("organic", organic_main), ("pkg-config", pc::main), ("pkgconf", pc::main)];

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn getenv<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

const HELP: &str = "\
Usage: organic [COMMAND]

  organic add NAME[SPEC]...   add libraries to this project and install them
  organic remove NAME...      remove them
  organic sync                install exactly what organic.lock lists
  organic update [NAME...]    re-resolve to the newest allowed versions
  organic search TERM         find packages (conda-forge, and vcpkg if present)
  organic info NAME           versions and dependencies of a package
      -g, --global            use the global environment instead of the project's
      --vcpkg, --pixi, --conda  choose the backend (default: the project's)
      --refresh               re-download the package index now

  organic              show the library prefixes this directory uses
  organic list         packages (pkg-config modules) in those prefixes
  organic which NAME   where NAME comes from, with its flags
  organic env [--sh|--cmd|--pwsh]
                       commands that set PATH, INCLUDE, LIB, PKG_CONFIG_PATH
                       and CMAKE_PREFIX_PATH for other shells
  organic pkg-config ARGS...
                       same as pkg-config

  organic clean        empty the package cache

Projects: a directory with organic.toml uses conda-forge (prebuilt, MSVC
compatible) installed into .organic/env; with vcpkg.json, `organic add`
runs vcpkg; with pixi.toml, pixi. A new project gets an organic.toml.

Prefixes come from, nearest project first: organic.toml + .organic/env,
.pixi/envs/<env>, vcpkg.json with vcpkg_installed/<triplet>, then
CONDA_PREFIX, VCPKG_ROOT/installed/<triplet>, ORGANIC_PREFIX (a ;-list) and
the global environment. qpsh applies them when you cd into a project
(ORGANIC_AUTO=0 turns that off).
";

/// Installed packages: conda-meta records, vcpkg's info lists, else .pc files.
fn count_packages(p: &Prefix) -> usize {
    let count = |d: std::path::PathBuf, f: &dyn Fn(&str) -> bool| std::fs::read_dir(d).map(|rd| rd.flatten().filter(|e| f(&e.file_name().to_string_lossy())).count()).unwrap_or(0);
    match p.kind {
        Kind::Organic | Kind::Global | Kind::Conda | Kind::Pixi => {
            if let Some(env) = p.root.parent() {
                return count(env.join("conda-meta"), &|n| n.ends_with(".json"));
            }
        }
        Kind::VcpkgManifest | Kind::VcpkgClassic => {
            if let Some(inst) = p.root.parent() {
                let t = format!("_{}.list", p.detail);
                return count(inst.join("vcpkg").join("info"), &|n| n.ends_with(&t));
            }
        }
        Kind::Explicit => {}
    }
    count_pc(p)
}

fn count_pc(p: &Prefix) -> usize {
    p.pkgconfig_dirs()
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|rd| rd.flatten())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".pc"))
        .count()
}

fn rel(p: &Path, cwd: &Path) -> String {
    let s = qcore::display_path(p);
    let c = qcore::display_path(cwd);
    match s.strip_prefix(&format!("{}/", c.trim_end_matches('/'))) {
        Some(r) => format!("./{r}"),
        None => s,
    }
}

fn is_active(p: &Prefix, env: &[(String, String)]) -> bool {
    let want = entries(std::slice::from_ref(p));
    want.iter().any(|(_, e)| !e.is_empty())
        && want.iter().all(|(var, add)| {
            let cur = getenv(env, var).map(prefix::split_list).unwrap_or_default();
            add.iter().all(|a| cur.iter().any(|c| prefix::same_path(Path::new(c), Path::new(a))))
        })
}

pub fn organic_main(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    conda::set_home_from_env(ctx.env);
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("status");
    let env = ctx.env;
    let cwd = ctx.cwd;
    match cmd {
        "help" | "--help" | "-h" => {
            let _ = ctx.stdout.write_all(HELP.as_bytes());
            0
        }
        "--version" | "version" => {
            let _ = writeln!(ctx.stdout, "organic {VERSION} (qpsh)");
            0
        }
        "pkg-config" | "pkgconf" => {
            let mut a = vec!["pkg-config".to_string()];
            a.extend(args[2..].iter().cloned());
            pc::main(&a, ctx)
        }
        "status" => {
            let ps = detect(cwd, env);
            let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
            if ps.is_empty() {
                let _ = writeln!(out, "No library prefixes here.");
                let _ = writeln!(out, "organic looks for .pixi/envs, vcpkg.json + vcpkg_installed, CONDA_PREFIX, VCPKG_ROOT and ORGANIC_PREFIX.");
                let _ = writeln!(out, "For example: `vcpkg install` in a project with a vcpkg.json, then cd into it.");
                return 0;
            }
            for p in &ps {
                let state = if is_active(p, env) { "active" } else { "not applied" };
                let n = count_packages(p);
                let _ = writeln!(out, "{:<22} {}  ({n} package{}, {state})", p.label(), rel(&p.root, cwd), if n == 1 { "" } else { "s" });
                let _ = writeln!(out, "{:<22} from {}", "", if p.source.contains('/') { rel(Path::new(&p.source), cwd) } else { p.source.clone() });
            }
            0
        }
        "list" => {
            let ps = detect(cwd, env);
            let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
            let popts = pc::ParseOpts { define_prefix: true, prefix_var: "prefix", globals: &[], sysroot: "" };
            for p in &ps {
                let _ = writeln!(out, "{}  {}", p.label(), rel(&p.root, cwd));
                let mut mods: Vec<(String, String, String)> = Vec::new();
                for d in p.pkgconfig_dirs() {
                    let Ok(rd) = std::fs::read_dir(&d) else { continue };
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().into_owned();
                        if let Some(m) = n.strip_suffix(".pc") {
                            if let Ok((pc, _)) = pc::parse(&e.path(), m, &popts) {
                                mods.push((m.to_string(), pc.version().to_string(), pc.field("description").to_string()));
                            }
                        }
                    }
                }
                mods.sort();
                for (m, v, d) in mods {
                    let _ = writeln!(out, "  {m:<28} {v:<12} {d}");
                }
            }
            0
        }
        "which" => {
            let Some(name) = args.get(2) else {
                let _ = writeln!(ctx.stderr, "organic: which: package name required");
                return 2;
            };
            let dirs = pc::search_path(cwd, env, &[], false);
            let popts = pc::ParseOpts { define_prefix: true, prefix_var: "prefix", globals: &[], sysroot: "" };
            let file = format!("{name}.pc");
            let Some(path) = dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()) else {
                let _ = writeln!(ctx.stderr, "organic: no package '{name}' in the search path (see `organic`)");
                return 1;
            };
            let ps = detect(cwd, env);
            let from = ps.iter().find(|p| p.pkgconfig_dirs().iter().any(|d| path.starts_with(d))).map(|p| p.label()).unwrap_or_else(|| "PKG_CONFIG_PATH".into());
            match pc::parse(&path, name, &popts) {
                Ok((pc, _)) => {
                    let _ = writeln!(ctx.stdout, "{name} {} ({from})", pc.version());
                    let _ = writeln!(ctx.stdout, "  file    {}", rel(&path, cwd));
                    let _ = writeln!(ctx.stdout, "  cflags  {}", pc.field("cflags"));
                    let _ = writeln!(ctx.stdout, "  libs    {}", pc.field("libs"));
                    let req = pc.field("requires");
                    if !req.is_empty() {
                        let _ = writeln!(ctx.stdout, "  needs   {req}");
                    }
                    0
                }
                Err(e) => {
                    let _ = writeln!(ctx.stderr, "organic: {e}");
                    1
                }
            }
        }
        "env" => {
            // For other shells: prepend to *their* current values (this
            // shell may already have the entries applied).
            let style = args.get(2).map(|s| s.as_str()).unwrap_or("--sh");
            let ps = detect(cwd, env);
            let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
            for (var, add) in entries(&ps) {
                if add.is_empty() {
                    continue;
                }
                let val = add.join(";");
                let _ = match style {
                    "--cmd" => writeln!(out, "if defined {var} (set \"{var}={val};%{var}%\") else (set \"{var}={val}\")"),
                    "--pwsh" | "--powershell" => {
                        let v = val.replace('\'', "''");
                        writeln!(out, "$env:{var} = '{v}' + $(if ($env:{var}) {{ ';' + $env:{var} }} else {{ '' }})")
                    }
                    _ => writeln!(out, "export {var}='{}'\"${{{var}:+;${var}}}\"", val.replace('\'', "'\\''")),
                };
            }
            0
        }
        "__decompress" | "__msgpack" | "__get" => debug(cmd, &args[2..], ctx),
        "add" | "remove" | "rm" | "uninstall" | "sync" | "install" | "update" | "upgrade" => manage(cmd, &args[2..], ctx),
        "search" => search(&args[2..], ctx),
        "info" | "show" => info(&args[2..], ctx),
        "clean" => clean(ctx),
        other => {
            let _ = writeln!(ctx.stderr, "organic: unknown command '{other}' (try `organic help`)");
            2
        }
    }
}

/// Hidden helpers for testing the decoders against reference tools.
fn debug(cmd: &str, args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let res: Result<Vec<u8>, String> = (|| {
        let input = args.first().ok_or("missing argument")?;
        match cmd {
            "__get" => net::fetch(input),
            _ => {
                let data = std::fs::read(ctx.path(input)).map_err(|e| e.to_string())?;
                let raw = if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                    zstd::decompress(&data)?
                } else if data.starts_with(b"BZh") {
                    bzip2::decompress(&data)?
                } else {
                    data
                };
                if cmd == "__msgpack" {
                    Ok(value::to_json(&value::parse_msgpack(&raw)?).into_bytes())
                } else {
                    Ok(raw)
                }
            }
        }
    })();
    match res {
        Ok(b) => match args.get(1) {
            Some(out) => match std::fs::write(ctx.path(out), &b) {
                Ok(()) => 0,
                Err(e) => {
                    let _ = writeln!(ctx.stderr, "organic: {e}");
                    1
                }
            },
            None => {
                let _ = ctx.stdout.write_all(&b);
                0
            }
        },
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {e}");
            1
        }
    }
}

fn manage(cmd: &str, args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    use project::{Backend, Manifest};
    let action = match cmd {
        "add" => "add",
        "remove" | "rm" | "uninstall" => "remove",
        "update" | "upgrade" => "update",
        _ => "sync",
    };
    let (mut global, mut force, mut refresh) = (false, None, false);
    let mut names: Vec<String> = Vec::new();
    for a in args {
        match a.as_str() {
            "-g" | "--global" => global = true,
            "--vcpkg" => force = Some(Backend::Vcpkg),
            "--pixi" => force = Some(Backend::Pixi),
            "--conda" | "--conda-forge" => force = Some(Backend::Conda),
            "--refresh" => refresh = true,
            x if x.starts_with("--") => {
                let _ = writeln!(ctx.stderr, "organic: {cmd}: unknown option {x}");
                return 2;
            }
            _ => names.push(a.clone()),
        }
    }
    if matches!(action, "add" | "remove") && names.is_empty() {
        let _ = writeln!(ctx.stderr, "organic: {cmd}: package names required (e.g. `organic {cmd} zlib`)");
        return 2;
    }
    let cwd = ctx.cwd.to_path_buf();
    let env = ctx.env.to_vec();
    let p = project::find(&cwd, global, force);
    let res = match p.backend {
        Backend::Vcpkg => project::vcpkg_cmd(ctx, &p, action, &names),
        Backend::Pixi => project::pixi_cmd(ctx, &p, action, &names),
        Backend::Conda => {
            let mpath = p.root.join(project::MANIFEST);
            let mut m = Manifest::read(&mpath);
            let original = std::fs::read(&mpath).ok();
            let mut changed = false;
            for n in &names {
                match action {
                    "add" => {
                        let ms = conda::MatchSpec::parse(n);
                        if ms.name.is_empty() {
                            let _ = writeln!(ctx.stderr, "organic: bad package spec '{n}'");
                            return 2;
                        }
                        let mut spec = ms.version_text.trim_start_matches('=').to_string();
                        if ms.version_text.starts_with("==") || (ms.version_text.starts_with('=') && !ms.version_text.starts_with("==")) {
                            spec = ms.version_text.clone();
                        }
                        if let Some(b) = &ms.build {
                            spec = format!("{} {b}", if spec.is_empty() { "*" } else { &spec });
                        }
                        m.set(&ms.name, if spec.is_empty() { "*" } else { &spec });
                        changed = true;
                    }
                    "remove" => {
                        if m.remove(n) {
                            changed = true;
                        } else {
                            let _ = writeln!(ctx.stderr, "organic: {n} is not in {}", qcore::display_path(&mpath));
                        }
                    }
                    _ => {}
                }
            }
            if action == "remove" && !changed {
                return 1;
            }
            if action != "sync" && action != "update" || changed {
                if let Some(d) = mpath.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                if let Err(e) = m.write(&mpath) {
                    let _ = writeln!(ctx.stderr, "organic: {e}");
                    return 1;
                }
            } else if !mpath.is_file() {
                let _ = writeln!(ctx.stderr, "organic: no organic.toml here; start with `organic add NAME`");
                return 1;
            }
            let update = match action {
                "update" => Some(names.clone()),
                _ => None,
            };
            let o = project::CondaOpts { refresh, update, command: format!("organic {}", args.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")) };
            let ui = project::Ui { err: std::sync::Mutex::new(&mut *ctx.stderr) };
            let mut r = project::conda_sync(&p, &m, &env, &cwd, &o, &ui);
            if r.is_ok() && action == "add" {
                // A package without headers or import libraries (dav1d,
                // libdav1d on conda-forge) usually has a -devel companion.
                let added: Vec<String> = names.iter().map(|n| conda::MatchSpec::parse(n).name).collect();
                let companions = project::dev_companions(&p, &m, &added);
                if !companions.is_empty() {
                    for (pkg, dev) in &companions {
                        ui.say(&format!("{pkg} has no headers or libraries to build against; adding {dev}, which has them"));
                        m.set(dev, "*");
                    }
                    r = m.write(&mpath).and_then(|_| project::conda_sync(&p, &m, &env, &cwd, &o, &ui));
                }
            }
            if r.is_err() && action == "add" {
                // Don't leave a manifest that cannot be solved.
                match &original {
                    Some(t) => {
                        let _ = std::fs::write(&mpath, t);
                    }
                    None => {
                        let _ = std::fs::remove_file(&mpath);
                    }
                }
            }
            r
        }
    };
    match res {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {e}");
            1
        }
    }
}

fn channel_for(ctx: &qcore::Ctx) -> conda::Channel {
    let p = project::find(ctx.cwd, false, None);
    let m = project::Manifest::read(&p.root.join(project::MANIFEST));
    conda::Channel::new(&m.channel, false)
}

fn search(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let term = args.iter().filter(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>().join(" ").to_lowercase();
    if term.is_empty() {
        let _ = writeln!(ctx.stderr, "organic: search: what should I look for?");
        return 2;
    }
    let chan = channel_for(ctx);
    let names = match chan.all_names() {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {e}");
            return 1;
        }
    };
    // Linux "CDT" repackagings (libfoo-cos7-x86_64) are noise here.
    let cdt = |n: &str| ["-x86_64", "-aarch64", "-ppc64le", "-s390x"].iter().any(|a| n.ends_with(a)) && ["-cos", "-amzn2", "-conda"].iter().any(|t| n.contains(t));
    let mut hits: Vec<(u8, String)> = names
        .into_iter()
        .filter(|n| !cdt(n))
        .filter_map(|n| {
            let rank = if n == term {
                0
            } else if n.starts_with(&term) || n.strip_prefix("lib").is_some_and(|r| r.starts_with(&term)) {
                1
            } else if n.contains(&term) {
                2
            } else {
                return None;
            };
            Some((rank, n))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(&b.1)));
    let more = hits.len().saturating_sub(20);
    hits.truncate(20);
    let names: Vec<String> = hits.into_iter().map(|(_, n)| n).collect();
    let rows: std::sync::Mutex<Vec<(usize, String)>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for (i, n) in names.iter().enumerate() {
            let (chan, rows) = (&chan, &rows);
            s.spawn(move || {
                let line = match chan.records(n) {
                    Ok(rs) => match rs.iter().find(|r| r.subdir == "win-64").or(rs.first()) {
                        Some(r) => format!("  {:<30} {:<14} {}{}", n, r.version, r.license, if r.subdir == "noarch" { "  (noarch)" } else { "" }),
                        None => format!("  {n}"),
                    },
                    Err(_) => format!("  {n}"),
                };
                rows.lock().unwrap().push((i, line));
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort();
    let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
    let _ = writeln!(out, "conda-forge (prebuilt; `organic add NAME`):");
    if rows.is_empty() {
        let _ = writeln!(out, "  nothing matches '{term}'");
    }
    for (_, l) in rows {
        let _ = writeln!(out, "{l}");
    }
    if more > 0 {
        let _ = writeln!(out, "  ... and {more} more");
    }
    let _ = out.flush();
    drop(out);
    if let Some(vcpkg) = project::find_vcpkg(ctx.env) {
        let cmd = format!("\"{}\" search {} 2>&1", vcpkg.display(), term.replace(['"', '&', '|', '<', '>', ';'], ""));
        if let Ok(mut r) = ctx.host.popen_read(&cmd) {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut r, &mut buf);
            let st = r.wait();
            let lines: Vec<&str> = buf.lines().filter(|l| !l.trim().is_empty() && !l.contains("If your port is not listed")).collect();
            if st == 0 && !lines.is_empty() {
                let _ = writeln!(ctx.stdout, "\nvcpkg (builds from source; `organic add --vcpkg NAME`):");
                for l in lines.iter().take(20) {
                    let _ = writeln!(ctx.stdout, "  {l}");
                }
            }
        }
    }
    0
}

fn info(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let Some(name) = args.first() else {
        let _ = writeln!(ctx.stderr, "organic: info: package name required");
        return 2;
    };
    let chan = channel_for(ctx);
    let rs = match chan.records(&name.to_lowercase()) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {e}");
            return 1;
        }
    };
    let Some(r) = rs.first() else {
        let _ = writeln!(ctx.stderr, "organic: no package '{name}' on {} (try `organic search {name}`)", chan.base);
        return 1;
    };
    let mut versions: Vec<String> = Vec::new();
    for x in rs.iter() {
        if !versions.contains(&x.version) {
            versions.push(x.version.clone());
        }
    }
    let n = versions.len();
    versions.truncate(12);
    let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
    let _ = writeln!(out, "{} {} ({}, {})", r.name, r.version, r.subdir, install::human(r.size));
    let _ = writeln!(out, "  license   {}", r.license);
    let _ = writeln!(out, "  versions  {}{}", versions.join(", "), if n > 12 { format!(" (+{} older)", n - 12) } else { String::new() });
    let _ = writeln!(out, "  build     {} (built {})", r.build, install::fmt_time(r.timestamp / 1000).split(' ').next().unwrap_or(""));
    if r.depends.is_empty() {
        let _ = writeln!(out, "  needs     nothing");
    } else {
        let _ = writeln!(out, "  needs     {}", r.depends.join(", "));
    }
    0
}

fn clean(ctx: &mut qcore::Ctx) -> i32 {
    let dir = install::pkgs_dir();
    let mut size = 0u64;
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                match e.metadata() {
                    Ok(m) if m.is_dir() => stack.push(e.path()),
                    Ok(m) => size += m.len(),
                    _ => {}
                }
            }
        }
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {
            let _ = writeln!(ctx.stdout, "organic: removed the package cache ({}); environments keep their files", install::human(size));
            0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _ = writeln!(ctx.stdout, "organic: the package cache is already empty");
            0
        }
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {}: {e}", dir.display());
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn data(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
    }

    #[test]
    fn decoders_match_reference_tools() {
        let plain = data("sample.txt");
        assert_eq!(crate::zstd::decompress(&data("sample.txt.zst")).unwrap(), plain);
        assert_eq!(crate::zstd::decompress(&data("sample-fast.txt.zst")).unwrap(), plain);
        assert_eq!(crate::bzip2::decompress(&data("sample.txt.bz2")).unwrap(), plain);
        assert!(crate::zstd::decompress(b"not zstd").is_err());
        assert!(crate::bzip2::decompress(b"BZh9garbage").is_err());
    }

    #[test]
    fn manifest_edits_keep_comments() {
        let dir = std::env::temp_dir().join(format!("organic-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("organic.toml");
        std::fs::write(&p, "# my libs\n[dependencies]\nzlib = \"*\"  # compression\n\n[organic]\nchannel = \"conda-forge\"\n").unwrap();
        let mut m = crate::project::Manifest::read(&p);
        assert_eq!(m.deps, vec![("zlib".to_string(), "*".to_string())]);
        m.set("openssl", ">=3");
        m.set("zlib", "1.3.*");
        m.write(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert_eq!(t, "# my libs\n[dependencies]\nzlib = \"1.3.*\"\nopenssl = \">=3\"\n\n[organic]\nchannel = \"conda-forge\"\n");
        let mut m = crate::project::Manifest::read(&p);
        assert!(m.remove("zlib"));
        assert!(!m.remove("nothere"));
        m.write(&p).unwrap();
        let m2 = crate::project::Manifest::read(&p);
        assert_eq!(m2.deps, vec![("openssl".to_string(), ">=3".to_string())]);
        let mut fresh = crate::project::Manifest::read(&dir.join("none.toml"));
        fresh.set("zlib", "*");
        assert!(fresh.specs()[0].name == "zlib");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
