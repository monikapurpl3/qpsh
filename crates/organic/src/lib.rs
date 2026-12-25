//! organic: one view over the native, MSVC-compatible library ecosystems
//! (vcpkg, conda-forge via conda or pixi, explicit prefixes), so that
//! `./configure`, CMake, make and compilers find libraries without setup.
//!
//! This crate provides the `organic` command, a pkgconf-compatible
//! `pkg-config`, and the prefix detection qpsh uses to set PATH, INCLUDE,
//! LIB, PKG_CONFIG_PATH and CMAKE_PREFIX_PATH when you enter a project.

pub use qarchive::{archive, bzip2, zstd};
pub mod conda;
pub mod install;
pub mod net;
pub mod pc;
pub mod ports;
pub mod prefix;
pub mod project;
pub mod scan;
pub mod toolchain;
pub mod trust;
pub mod value;

pub use toolchain::{family_from, Family};
pub use prefix::{activation, generation, detect, untrusted, entries, invalidate, prepend, remove, split_list, Activation, Kind, Prefix, DETECT_VARS};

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
  organic scan [DIR] [--add]  read the project's build files (CMake, Meson,
                              configure, makefiles): the libraries it uses,
                              which are here, and what to add for the rest;
                              --add installs the missing required ones
      -g, --global            use the global environment instead of the project's
      --vcpkg, --pixi, --conda  choose the backend (default: the project's)
      --refresh               re-download the package index now

  organic              show the library prefixes this directory uses
  organic list         packages (pkg-config modules) in those prefixes
  organic which NAME   where NAME comes from, with its flags
  organic env [--sh|--cmd|--pwsh]
                       commands that set PATH, INCLUDE, LIB, PKG_CONFIG_PATH,
                       CMAKE_PREFIX_PATH, C_INCLUDE_PATH,
                       CPLUS_INCLUDE_PATH and LIBRARY_PATH for other shells
  organic pkg-config ARGS...
                       same as pkg-config

  organic allow [DIR]  use the libraries and programs that came with this
                       project, or that pixi or vcpkg put there
  organic deny [DIR]   don't, also not those organic installed

  organic toolchain [NAME]
                       whose C++ libraries this project uses: msvc (MSVC,
                       clang, Intel), gnu (MinGW gcc), llvm-mingw or zig;
                       with NAME, choose one

  organic clean        empty the package cache

Projects: a directory with organic.toml uses conda-forge (prebuilt)
installed into .organic/env; libraries conda-forge doesn't have (or added
with --vcpkg) go in its [vcpkg] section and are built by vcpkg into
.organic/vcpkg. With vcpkg.json, `organic add` runs vcpkg; with pixi.toml,
pixi. A new project gets an organic.toml.

Compilers: conda-forge's libraries are made with MSVC. C libraries work with
every compiler, C++ libraries only with MSVC, clang and Intel's; for gcc,
llvm-mingw and zig vcpkg builds those with that compiler, from source. The
compiler is the one in ORGANIC_TOOLCHAIN or CC, else the project's
(`organic toolchain`, or gcc when `organic add gcc gxx` installed it).

Prefixes come from, nearest project first: organic.toml + .organic/env,
.pixi/envs/<env>, vcpkg.json with vcpkg_installed/<triplet>, then
CONDA_PREFIX, VCPKG_ROOT/installed/<triplet>, ORGANIC_PREFIX (a ;-list) and
the global environment. qpsh applies them when you cd into a project
(ORGANIC_AUTO=0 turns that off), if organic made them on this PC or you
allowed them: their programs come before yours in PATH.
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
    // Prefixes may appear or change: the shell's cached detection is stale.
    invalidate();
    let st = organic_cmd(args, ctx);
    for w in conda::take_warnings() {
        let _ = writeln!(ctx.stderr, "organic: warning: {w}");
    }
    invalidate();
    st
}

fn organic_cmd(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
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
            let blocked = untrusted(cwd, env);
            let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
            for p in &blocked {
                let _ = writeln!(out, "{:<22} {}  (not used: `organic allow` if you trust this project)", p.label(), rel(&p.root, cwd));
            }
            let (family, why) = family_from(cwd, env);
            if family.mingw() {
                let _ = writeln!(out, "Libraries for {} ({why})", family.compiler());
            }
            if ps.is_empty() && !blocked.is_empty() {
                return 0;
            }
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
            let p = project::find(cwd, false, None);
            if family.mingw() && p.backend == project::Backend::Conda && !p.vcpkg_dir(family).join("vcpkg_installed").is_dir() {
                let m = project::Manifest::read(&p.root.join(project::MANIFEST));
                let names: Vec<String> = m.vcpkg.iter().map(|(n, _)| n.clone()).chain(project::for_vcpkg(&p, &m).into_iter().map(|(n, _)| n)).collect();
                if !names.is_empty() {
                    let _ = writeln!(out, "Not built for {} yet: {} (`organic sync` does)", family.compiler(), names.join(", "));
                }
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
            for p in untrusted(cwd, env) {
                let _ = writeln!(ctx.stderr, "organic: leaving out {} ({UNTRUSTED})", rel(&p.root, cwd));
            }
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
        "scan" => scan_cmd(&args[2..], ctx),
        "info" | "show" => info(&args[2..], ctx),
        "toolchain" => toolchain_cmd(&args[2..], ctx),
        "allow" | "deny" => trust_cmd(cmd, &args[2..], ctx),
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
    // In an organic project, --vcpkg means "this library from vcpkg": it
    // goes in organic.toml's [vcpkg] section.
    let natural = project::find(&cwd, global, None);
    let vcpkg_flag = force == Some(Backend::Vcpkg) && natural.backend == Backend::Conda;
    let p = if vcpkg_flag { natural } else { project::find(&cwd, global, force) };
    let made = p.root.join(match p.backend {
        Backend::Conda => ".organic",
        Backend::Vcpkg => "vcpkg_installed",
        Backend::Pixi => ".pixi",
    });
    // What organic makes here is used from now on; what was there already
    // doesn't become trusted by adding to it.
    let _new = match if p.global { Ok(None) } else { trust::make(&made).map(Some) } {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {e}");
            return 1;
        }
    };
    if !p.global && p.backend == Backend::Conda && !trust::trusted(&trust::deciding(&made, &p.root)) {
        let _ = writeln!(ctx.stderr, "organic: not using {}: {UNTRUSTED}\norganic: or delete it, and `organic {cmd}` makes a new one", rel(&made, &cwd));
        return 1;
    }
    let res = match p.backend {
        Backend::Vcpkg => project::vcpkg_cmd(ctx, &p, action, &names),
        Backend::Pixi => project::pixi_cmd(ctx, &p, action, &names),
        Backend::Conda => {
            let mpath = p.root.join(project::MANIFEST);
            let mut m = Manifest::read(&mpath);
            let original = std::fs::read(&mpath).ok();
            let had: Vec<String> = m.deps.iter().map(|(n, _)| n.clone()).collect();
            let mut changed = false;
            let have_vcpkg = project::find_vcpkg(&env).is_some();
            let mut on_conda_forge: Option<Vec<String>> = None;
            for n in &names {
                match action {
                    "add" => {
                        let mut ms = conda::MatchSpec::parse(n);
                        if !vcpkg_flag && !ms.name.is_empty() && !m.vcpkg.iter().chain(&m.deps).any(|(k, _)| *k == ms.name) {
                            let chan = conda::Channel::new(&m.channel, refresh);
                            let all = on_conda_forge.get_or_insert_with(|| chan.all_names().unwrap_or_default());
                            if let Some(real) = scan::conda_name(&ms.name, all) {
                                // Not there, or taken by a Python package
                                // (boost, protobuf, lz4).
                                let python = || !names.iter().chain(&had).any(|n| n == "python") && scan::python_packages(&chan, &[ms.name.clone()]).contains(&ms.name);
                                if all.binary_search(&ms.name).is_err() || python() {
                                    let _ = writeln!(ctx.stderr, "organic: {} is called {real} on {}", ms.name, m.channel);
                                    ms.name = real;
                                }
                            }
                        }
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
                        // conda-forge first (prebuilt); vcpkg builds what it
                        // doesn't have, with organic's own recipe if there
                        // is none in vcpkg.
                        let mut own = None;
                        if let Some(port) = ports::find(&ms.name) {
                            let all = on_conda_forge.get_or_insert_with(|| conda::Channel::new(&m.channel, refresh).all_names().unwrap_or_default());
                            if all.binary_search(&ms.name).is_err() {
                                ms.name = port.to_string();
                                own = ports::about(port);
                            }
                        }
                        let from_vcpkg = vcpkg_flag
                            || own.is_some()
                            || m.vcpkg.iter().any(|(k, _)| *k == ms.name)
                            || (have_vcpkg && !m.deps.iter().any(|(k, _)| *k == ms.name) && {
                                let all = on_conda_forge.get_or_insert_with(|| conda::Channel::new(&m.channel, refresh).all_names().unwrap_or_default());
                                !all.is_empty() && all.binary_search(&ms.name).is_err()
                            });
                        if from_vcpkg {
                            if !vcpkg_flag && !m.vcpkg.iter().any(|(k, _)| *k == ms.name) {
                                let _ = match &own {
                                    Some(a) => writeln!(ctx.stderr, "organic: {} {} isn't on {}; building it from its source, {}", a.name, a.version, m.channel, a.homepage),
                                    None => writeln!(ctx.stderr, "organic: {} isn't on {}; trying vcpkg, which builds from source", ms.name, m.channel),
                                };
                            }
                            if !spec.is_empty() && spec != "*" {
                                let _ = writeln!(ctx.stderr, "organic: note: vcpkg versions come from its baseline (organic.lock); ignoring '{spec}' for {}", ms.name);
                            }
                            m.set_in(project::VCPKG, &ms.name, "*");
                        } else {
                            m.set(&ms.name, if spec.is_empty() { "*" } else { &spec });
                        }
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
            // The conda-forge environment, unless the project has none.
            let conda_needed = !m.deps.is_empty() || p.env_dir().exists() || project::read_lock(&p.lock()).is_some_and(|(_, pins)| !pins.is_empty());
            let mut r = Ok(());
            if conda_needed {
                let o = project::CondaOpts { refresh, update: update.clone(), command: format!("organic {}", args.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")) };
                let ui = project::Ui { err: std::sync::Mutex::new(&mut *ctx.stderr) };
                r = project::conda_sync(&p, &m, &env, &cwd, &o, &ui);
                if r.is_ok() && action == "add" {
                    // A package without headers or import libraries (dav1d,
                    // libdav1d on conda-forge) usually has a -devel companion.
                    let added: Vec<String> = m.deps.iter().map(|(n, _)| n.clone()).filter(|n| !had.contains(n)).collect();
                    let companions = project::dev_companions(&p, &m, &added);
                    if !companions.is_empty() {
                        for (pkg, dev) in &companions {
                            if dev == "binutils" {
                                ui.say(&format!("{pkg} comes without ar, windres and strip; adding binutils, which has them"));
                            } else {
                                ui.say(&format!("{pkg} has no headers or libraries to build against; adding {dev}, which has them"));
                            }
                            m.set(dev, "*");
                        }
                        r = m.write(&mpath).and_then(|_| project::conda_sync(&p, &m, &env, &cwd, &o, &ui));
                    }
                }
            }
            if r.is_ok() {
                let update_vcpkg = update.as_ref().is_some_and(|u| u.is_empty() || u.iter().any(|n| m.vcpkg.iter().any(|(k, _)| k == n)));
                r = project::vcpkg_sync(ctx, &p, &m, update_vcpkg);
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

/// Why a project's libraries aren't used.
pub const UNTRUSTED: &str = "no record that organic made it on this PC; `organic allow` if you trust this project";

/// `organic allow [DIR]`, `organic deny [DIR]`.
fn trust_cmd(cmd: &str, args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let dir = args.first().map(|d| ctx.path(d)).unwrap_or_else(|| ctx.cwd.to_path_buf());
    if args.len() > 1 || args.first().is_some_and(|a| a.starts_with('-')) {
        let _ = writeln!(ctx.stderr, "Usage: organic {cmd} [DIR]");
        return 2;
    }
    if !dir.is_dir() {
        let _ = writeln!(ctx.stderr, "organic: {cmd}: {}: not a directory", qcore::display_path(&dir));
        return 1;
    }
    let new = || Some(project::find(&dir, false, None).root).filter(|r| r.join("pixi.toml").is_file());
    let Some(root) = prefix::project_root(&dir).or_else(new) else {
        let _ = writeln!(ctx.stderr, "organic: {cmd}: no project here (organic.toml, vcpkg.json or pixi.toml)");
        return 1;
    };
    let name = qcore::display_path(&root);
    let made = [".organic", ".pixi", "vcpkg_installed"].map(|d| root.join(d));
    let res = if cmd == "deny" {
        let mut dirs: Vec<&Path> = made.iter().map(|d| d.as_path()).collect();
        dirs.push(&root);
        trust::deny(&dirs).map(|was| if was { format!("no longer using the libraries in {name}") } else { format!("{name} wasn't allowed") })
    } else {
        let before = untrusted(&dir, ctx.env);
        trust::allow(&root).map(|_| {
            // Programs that now replace others: what to look at.
            let bins: Vec<std::path::PathBuf> = before.iter().flat_map(|p| p.bin_dirs()).collect();
            let path: Vec<String> = prefix::split_list(getenv(ctx.env, "PATH").unwrap_or(""));
            let mut same: Vec<String> = bins
                .iter()
                .filter_map(|d| std::fs::read_dir(d).ok())
                .flat_map(|rd| rd.flatten())
                .filter_map(|e| Some(e.file_name().to_string_lossy().to_ascii_lowercase().strip_suffix(".exe")?.to_string()))
                .filter(|n| path.iter().any(|d| !bins.iter().any(|b| prefix::same_path(b, Path::new(d))) && Path::new(d).join(format!("{n}.exe")).is_file()))
                .collect();
            same.sort();
            same.dedup();
            let more = same.len().saturating_sub(12);
            same.truncate(12);
            let mut s = format!("using the libraries and programs in {name}");
            if !same.is_empty() {
                s.push_str(&format!("\norganic: these programs there now come before yours: {}{}", same.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
            }
            s
        })
    };
    match res {
        Ok(s) => {
            let _ = writeln!(ctx.stdout, "organic: {s}");
            0
        }
        Err(e) => {
            let _ = writeln!(ctx.stderr, "organic: {cmd}: {e}");
            1
        }
    }
}

/// `organic toolchain [NAME]`.
fn toolchain_cmd(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let (f, why) = family_from(ctx.cwd, ctx.env);
    let Some(name) = args.first() else {
        let _ = writeln!(ctx.stdout, "{}  ({})", f.name(), if why.is_empty() { "the default" } else { &why });
        return 0;
    };
    let Some(new) = Family::parse(name) else {
        let _ = writeln!(ctx.stderr, "organic: toolchain: '{name}' is not one of {}", Family::ALL.map(|f| f.name()).join(", "));
        return 2;
    };
    let p = project::find(ctx.cwd, false, None);
    if p.backend != project::Backend::Conda {
        let _ = writeln!(ctx.stderr, "organic: toolchain: this project's libraries come from {}, not organic.toml", if p.backend == project::Backend::Vcpkg { "vcpkg.json (choose a triplet with VCPKG_TARGET_TRIPLET)" } else { "pixi.toml" });
        return 1;
    }
    let path = p.root.join(project::MANIFEST);
    let mut m = project::Manifest::read(&path);
    m.set_in("organic", "toolchain", new.name());
    if let Err(e) = m.write(&path) {
        let _ = writeln!(ctx.stderr, "organic: {e}");
        return 1;
    }
    let (now, why) = family_from(ctx.cwd, ctx.env);
    if now != new {
        let _ = writeln!(ctx.stderr, "organic: note: {why} says {} here, and goes first", now.name());
    }
    // Its C++ libraries.
    let m = project::Manifest::read(&path);
    if now == new && !(m.deps.is_empty() && m.vcpkg.is_empty()) { manage("sync", &[], ctx) } else { 0 }
}

fn scan_cmd(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let (mut dir, mut add) = (None, false);
    for a in args {
        match a.as_str() {
            "--add" => add = true,
            x if x.starts_with('-') => {
                let _ = writeln!(ctx.stderr, "organic: scan: unknown option {x}");
                return 2;
            }
            _ => dir = Some(a.clone()),
        }
    }
    let root = dir.as_deref().map(|d| ctx.path(d)).unwrap_or_else(|| ctx.cwd.to_path_buf());
    if !root.is_dir() {
        let _ = writeln!(ctx.stderr, "organic: scan: {}: not a directory", qcore::display_path(&root));
        return 2;
    }
    let s = scan::scan(&root);
    let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
    if s.wants.is_empty() {
        let _ = writeln!(out, "No libraries found in the build files of {}.", qcore::display_path(&root));
        let _ = writeln!(out, "organic scan reads CMakeLists.txt, *.cmake, meson.build, configure.ac, configure and makefiles.");
        return 0;
    }
    let p = project::find(&root, false, None);
    let m = project::Manifest::read(&p.root.join(project::MANIFEST));
    let chan = conda::Channel::new(&m.channel, false);
    let conda_names = chan.all_names().unwrap_or_default();
    let python = scan::python_packages(&chan, &scan::conda_candidates(&s.wants, &conda_names));
    // vcpkg's port list only when vcpkg is there and conda-forge lacks some.
    let need_vcpkg = project::find_vcpkg(ctx.env).is_some() && s.wants.iter().any(|w| scan::resolve(w, &conda_names, &[], &python).is_none());
    let ports = if need_vcpkg { scan::vcpkg_ports(ctx.env) } else { Vec::new() };
    let have = scan::have(&root, ctx.env);
    let rows = scan::rows(&s, &conda_names, &ports, &python, &have);
    let rel: Vec<String> = s.files.iter().map(|f| f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/")).collect();
    let shown = if rel.len() > 4 { format!("{} and {} more", rel[..4].join(", "), rel.len() - 4) } else { rel.join(", ") };
    let _ = writeln!(out, "Read {shown}.");
    let _ = writeln!(out);
    let w = rows.iter().map(|r| r.name.len()).max().unwrap_or(8).clamp(8, 24);
    let any_required = rows.iter().any(|r| r.required);
    let _ = writeln!(out, "  {}{:<w$}  {:<10} {:<12} asked for by", if any_required { "  " } else { "" }, "library", "here", "organic add");
    for r in &rows {
        let here = match &r.have {
            Some(v) if !v.is_empty() => v.clone(),
            Some(_) => "yes".into(),
            None => "missing".into(),
        };
        let from = match (&r.have, &r.source) {
            (Some(_), _) => "",
            (None, Some(scan::Source::CondaForge)) => "conda-forge",
            (None, Some(scan::Source::Vcpkg)) => "vcpkg",
            (None, Some(scan::Source::Organic)) => "from source",
            (None, None) => "?",
        };
        let mut asked = r.asked.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
        if r.asked.len() > 2 {
            asked.push_str(", ...");
        }
        if !r.options.is_empty() {
            asked.push_str(&format!("  [{}]", r.options.iter().take(2).cloned().collect::<Vec<_>>().join(", ")));
        }
        let mark = if !any_required { "" } else if r.required { "* " } else { "  " };
        let _ = writeln!(out, "  {mark}{:<w$}  {here:<10} {from:<12} {asked}", r.name);
    }
    let unix = scan::unix_only_names(&s);
    if !s.tools.is_empty() || !unix.is_empty() {
        let _ = writeln!(out);
    }
    if !s.tools.is_empty() {
        let _ = writeln!(out, "Programs it looks for: {}", s.tools.join(", "));
    }
    if !unix.is_empty() {
        let _ = writeln!(out, "Unix-only, not for a Windows build: {}", unix.join(", "));
    }
    let missing = |req: bool| rows.iter().filter(|r| r.have.is_none() && r.source.is_some() && r.required == req).map(|r| r.name.clone()).collect::<Vec<_>>();
    let (req, opt) = (missing(true), missing(false));
    let unknown: Vec<String> = rows.iter().filter(|r| r.have.is_none() && r.source.is_none()).map(|r| r.name.clone()).collect();
    let _ = writeln!(out);
    if any_required {
        let _ = writeln!(out, "* = required (the others are optional or behind an option).");
    }
    if !req.is_empty() {
        let _ = writeln!(out, "Missing and required: organic add {}", req.join(" "));
    } else if any_required {
        let _ = writeln!(out, "Everything required is here.");
    }
    if !opt.is_empty() {
        let _ = writeln!(out, "Optional, not here ({}): organic add NAME... for the ones you want.", opt.len());
    }
    if !unknown.is_empty() {
        let _ = writeln!(out, "Not on conda-forge{}: {}", if need_vcpkg { ", not in vcpkg, and organic has no recipe" } else { "" }, unknown.join(", "));
        let _ = writeln!(out, "  (If you build one yourself: ORGANIC_PREFIX=folder makes organic use it.)");
    }
    let _ = out.flush();
    drop(out);
    if add {
        if req.is_empty() {
            let _ = writeln!(ctx.stderr, "organic: nothing required is missing{}", if opt.is_empty() { "" } else { "; add the optional ones you want by name: organic add NAME..." });
            return 0;
        }
        if !qcore::display_path(&root).eq_ignore_ascii_case(&qcore::display_path(ctx.cwd)) {
            let _ = writeln!(ctx.stderr, "organic: scan --add adds to the project in the current directory: cd to {} first", qcore::display_path(&root));
            return 2;
        }
        return manage("add", &req, ctx);
    }
    0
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
    let own: Vec<ports::About> = ports::all().filter(|a| a.name.contains(&term) || a.description.to_lowercase().contains(&term) || ports::find(&term) == Some(a.name)).collect();
    if !own.is_empty() {
        let _ = writeln!(ctx.stdout, "\norganic's own recipes (built from the project's source; `organic add NAME`):");
        for a in own {
            let _ = writeln!(ctx.stdout, "  {:<30} {:<14} {}  {}", a.name, a.version, a.license, a.description);
        }
    }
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
        if let Some(a) = ports::find(name).and_then(ports::about) {
            let _ = writeln!(ctx.stdout, "{} {} (organic's own recipe: built from source)\n  about     {}\n  source    {}\n  license   {}", a.name, a.version, a.description, a.homepage, a.license);
            return 0;
        }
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
