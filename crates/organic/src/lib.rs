//! organic: one view over the native, MSVC-compatible library ecosystems
//! (vcpkg, conda-forge via conda or pixi, explicit prefixes), so that
//! `./configure`, CMake, make and compilers find libraries without setup.
//!
//! This crate provides the `organic` command, a pkgconf-compatible
//! `pkg-config`, and the prefix detection qpsh uses to set PATH, INCLUDE,
//! LIB, PKG_CONFIG_PATH and CMAKE_PREFIX_PATH when you enter a project.

pub use qarchive::{archive, bzip2, zstd};
pub mod conda;
mod home;
pub mod install;
pub mod net;
pub mod onpc;
mod page;
pub mod pc;
pub mod plan;
pub mod prefix;
pub mod project;
pub mod report;
pub mod scan;
pub mod source;
pub mod sources;
pub mod toolchain;
pub mod trust;
pub mod value;

pub use source::owner;
pub use toolchain::{family_from, Family};
pub use prefix::{activation, generation, detect, untrusted, entries, invalidate, prepend, remove, split_list, Activation, Kind, Prefix, DETECT_VARS};

use std::collections::HashMap;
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
                              NAME can be an address too: a repository, or
                              a .tar.gz of a library's source
  organic search TERM         find packages (conda-forge, vcpkg, ConanCenter,
                              xmake, Homebrew, Debian, GitHub)
  organic info NAME           versions and dependencies of a package
  organic scan [DIR] [--add]  read the project's build files (CMake, Meson,
                              configure, makefiles): the libraries it uses,
                              which are here, and what to add for the rest;
                              --add installs the missing required ones,
                              after asking
      -g, --global            use the global environment instead of the project's
      --vcpkg, --pixi, --conda  choose the backend (default: the project's)
      --refresh               re-download the package index now
      -y, --yes               don't ask before building libraries here

  organic              show the library prefixes this directory uses
  organic list         packages (pkg-config modules) in those prefixes
  organic which NAME   where NAME comes from, with its flags
  organic env [--sh|--cmd|--pwsh]
                       commands that set PATH, INCLUDE, LIB, PKG_CONFIG_PATH,
                       CMAKE_PREFIX_PATH, C_INCLUDE_PATH,
                       CPLUS_INCLUDE_PATH and LIBRARY_PATH for other shells
  organic tree [NAME...]
                       this project's packages and what each needs
  organic report FILE  the same with sources, checksums and licences, for
                       people or programs, as FILE's name says:
                         .html           a page with a drawing of who needs whom
                         .cdx.json       CycloneDX 1.6   (SBOMs: lists of what
                         .spdx.json      SPDX 2.3         a program is made of)
                         .json .dot .mmd JSON, Graphviz, Mermaid
                       (--html, --cyclonedx, --spdx, --json, --dot or --mermaid
                       say it too, and without FILE it goes to the terminal)
                       --name NAME     what to call the project in it
      -g, --global     the global environment instead (tree, report)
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
.organic/vcpkg. With vcpkg.json, if vcpkg was used there or with --vcpkg,
`organic add` runs vcpkg; with pixi.toml, pixi. Any other project gets an
organic.toml. NAME[PART,...] is a library with optional parts that vcpkg
builds in, for example portaudio[asio].

Libraries that are installed on this PC already (Qt, Boost, an SDK) are used
as they are, unless the project asks for a newer version; --conda gets them
from conda-forge, and ORGANIC_INSTALLED=0 in the environment always does.

A library that neither of them has comes from ConanCenter, else from its own
source, whose address and checksum xmake's repository, Homebrew and Debian
list. It is built into .organic/source; [source] in organic.toml says from
where. conan:NAME, xmake:NAME, homebrew:NAME and debian:NAME choose one.

Before organic builds anything on this PC, also for `sync`, it shows all of
it with where it comes from, and asks. In a script, that needs --yes.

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
        Kind::Source => return source::installed(&p.root).len(),
        Kind::Explicit | Kind::Installed { .. } => {}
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
                let what = match p.kind {
                    Kind::Installed { .. } => "on this PC".to_string(),
                    _ => format!("{n} package{}", if n == 1 { "" } else { "s" }),
                };
                let _ = writeln!(out, "{:<22} {}  ({what}, {state})", p.label(), rel(&p.root, cwd));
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
        "tree" => report_cmd(true, &args[2..], ctx),
        "report" | "sbom" => report_cmd(false, &args[2..], ctx),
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
    manage_asking(cmd, args, plan::Ask::ToBuild, ctx)
}

/// `ask`: when to ask, without --yes. `Always` is for `scan --add`.
fn manage_asking(cmd: &str, args: &[String], ask: plan::Ask, ctx: &mut qcore::Ctx) -> i32 {
    let guessed = ask == plan::Ask::Always;
    let mut ask = ask;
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
            "-y" | "--yes" => ask = plan::Ask::Never,
            x if x.starts_with('-') => {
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
    // A vcpkg.json that nobody uses vcpkg with here: it came with the sources.
    // (vcpkg would build all of them, and the file would be changed.)
    let theirs = action == "add" && force.is_none() && natural.backend == Backend::Vcpkg && prefix::manifest_installed_dirs(&natural.root).is_empty();
    let p = if theirs {
        let _ = writeln!(ctx.stderr, "organic: leaving this project's vcpkg.json as it is, with which vcpkg would build everything (--vcpkg uses it)");
        project::Project { backend: Backend::Conda, ..natural }
    } else if vcpkg_flag {
        natural
    } else {
        project::find(&cwd, global, force)
    };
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
    let only_names = plan::Plan { ready: names.clone(), ..Default::default() };
    if guessed && p.backend != Backend::Conda && !only_names.confirm(ctx, ask) {
        return 1;
    }
    let res = match p.backend {
        Backend::Vcpkg => project::vcpkg_cmd(ctx, &p, action, &names, if ask == plan::Ask::Always { plan::Ask::ToBuild } else { ask }),
        Backend::Pixi => project::pixi_cmd(ctx, &p, action, &names),
        Backend::Conda => {
            let mpath = p.root.join(project::MANIFEST);
            let mut m = Manifest::read(&mpath);
            let original = std::fs::read(&mpath).ok();
            let had: Vec<String> = m.deps.iter().map(|(n, _)| n.clone()).collect();
            let in_source: Vec<String> = m.source.iter().map(|(n, _)| n.clone()).collect();
            let mut changed = false;
            if !m.wrong.is_empty() {
                let _ = writeln!(ctx.stderr, "organic: {}: not names of libraries: {}", qcore::display_path(&mpath), m.wrong.join(", "));
                return 1;
            }
            // What this PC has needn't be got.
            let dot = p.root.join(".organic");
            let had_here: Vec<String> = if p.global { Vec::new() } else { onpc::used(&dot).into_iter().map(|(n, _)| n).collect() };
            let mut old = m.clone();
            old.hide(&had_here);
            let mut here = Here { kits: None, off: p.global || force.is_some() || getenv(&env, "ORGANIC_INSTALLED") == Some("0"), family: toolchain::family_from(&p.root, &project::with_env_bin(&p, env.clone())).0, least: None };
            let mut new_here: Vec<String> = Vec::new();
            let mut find = Finder { chan: conda::Channel::new(&m.channel, refresh), conda: None, vcpkg: None, others: None, needs: Vec::new(), guessed, from: HashMap::new(), typed: HashMap::new(), needed_by: HashMap::new(), or_vcpkg: HashMap::new() };
            // More places for those that may not build.
            let mut places: HashMap<String, Vec<sources::Found>> = HashMap::new();
            // Names to add, with the library that needs them.
            let mut todo: std::collections::VecDeque<(String, Option<String>)> = names.iter().map(|n| (n.clone(), None)).collect();
            while let Some((n, needed_by)) = todo.pop_front().filter(|_| action != "sync" && action != "update") {
                if action == "remove" {
                    // (`boost` is `libboost-devel` there.)
                    let listed: Vec<String> = [&m.deps, &m.vcpkg, &m.source].into_iter().flatten().map(|(k, _)| k.clone()).collect();
                    let n = if listed.contains(&n) { n } else { listed.into_iter().find(|k| scan::same_library(&n, k)).unwrap_or(n) };
                    let was = had_here.contains(&n);
                    if let Err(e) = onpc::set_used(&dot, &n, None) {
                        let _ = writeln!(ctx.stderr, "organic: {e}");
                    }
                    if m.remove(&n) || was {
                        changed = true;
                    } else {
                        let _ = writeln!(ctx.stderr, "organic: {n} is not in {}", qcore::display_path(&mpath));
                    }
                    continue;
                }
                if let Some((kit, name, place)) = here.take(ctx, &p, &mut find, &n) {
                    if let Some((section, spec)) = place {
                        m.set_in(section, &name, &spec);
                    }
                    if let Err(e) = onpc::set_used(&dot, &name, Some(&kit)) {
                        let _ = writeln!(ctx.stderr, "organic: {e}");
                        return 1;
                    }
                    new_here.push(name);
                    changed = true;
                    continue;
                }
                // Another one than the installed is wanted.
                let base = project::with_features(&n).map_or_else(|| conda::MatchSpec::parse(&n).name, |(port, _)| port.to_string());
                for u in had_here.iter().filter(|u| needed_by.is_none() && (**u == base || scan::same_library(&base, u))) {
                    if let Err(e) = onpc::set_used(&dot, u, None) {
                        let _ = writeln!(ctx.stderr, "organic: {e}");
                    }
                    new_here.retain(|n| n != u);
                }
                let known = m.clone();
                let r = match &needed_by {
                    Some(by) => find.needed(ctx, &mut m, &n, by, &mut places),
                    None => find.add(ctx, &p, &mut m, &n, vcpkg_flag, &mut places),
                };
                match r {
                    Ok(needs) => {
                        find.note(&known, &m, &n, needed_by);
                        changed = true;
                        todo.extend(needs);
                    }
                    Err(e) => {
                        let _ = writeln!(ctx.stderr, "organic: {e}");
                        for (n, _) in m.source.iter().filter(|e| !old.source.contains(e)) {
                            source::forget(ctx, &p, n);
                        }
                        return if e.starts_with("bad package spec") { 2 } else { 1 };
                    }
                }
            }
            if action == "sync" && !here.off {
                // Somebody else's project: what isn't in its environment yet may
                // be on this PC.
                let there: Vec<String> = install::Env::new(p.env_dir()).installed().into_iter().map(|i| i.name).collect();
                let todo: Vec<String> = [&m.deps, &m.vcpkg, &m.source].into_iter().flatten().map(|(n, _)| n.clone()).filter(|n| !there.contains(n) && !had_here.contains(n)).collect();
                for n in todo.iter().filter(|_| !dot.join("env").exists()) {
                    if let Some((kit, _, _)) = here.take(ctx, &p, &mut find, n) {
                        if onpc::set_used(&dot, n, Some(&kit)).is_ok() {
                            new_here.push(n.clone());
                        }
                    }
                }
            }
            if action == "remove" {
                new_here.clear();
            }
            new_here.extend(had_here.iter().filter(|n| onpc::used(&dot).iter().any(|(u, _)| u == *n)).cloned());
            m.hide(&new_here);
            let needed: Vec<String> = find.needs.iter().map(|(n, _)| n).filter(|n| !names.contains(n)).cloned().collect();
            if !needed.is_empty() {
                // They are built in the order they have there.
                for n in needs_first(&m.source, &find.needs) {
                    if let Some((n, spec)) = m.source.iter().find(|(k, _)| *k == n).cloned() {
                        m.remove(&n);
                        m.set_in(project::SOURCE, &n, &spec);
                    }
                }
            }
            if action == "update" {
                for (n, spec) in m.source.clone().into_iter().filter(|(n, _)| names.is_empty() || names.contains(n)) {
                    match source::update(ctx, &n, &spec) {
                        Ok(new) if new != spec => {
                            let _ = writeln!(ctx.stderr, "organic: {n}: {}", new.split('#').next().unwrap_or(&new));
                            m.set_in(project::SOURCE, &n, &new);
                            changed = true;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let _ = writeln!(ctx.stderr, "organic: {n}: {e}");
                        }
                    }
                }
            }
            if action == "remove" && !changed {
                return 1;
            }
            // Everything at once, before anything is written or installed.
            let plan = match find.plan(ctx, &p, &m, &old, action == "update", &places) {
                Ok(plan) => plan,
                Err(e) => {
                    let _ = writeln!(ctx.stderr, "organic: {e}");
                    return 1;
                }
            };
            if !plan.confirm(ctx, ask) {
                for i in &plan.build {
                    source::forget(ctx, &p, &i.name);
                }
                if action == "remove" {
                    if let Err(e) = m.write(&mpath) {
                        let _ = writeln!(ctx.stderr, "organic: {e}");
                    }
                }
                return 1;
            }
            // Agreed to is what was shown: more that vcpkg turns out to need, or
            // to build for a gcc, is asked about when it's known.
            let agreed: Vec<String> = plan.vcpkg.iter().chain(plan.vcpkg_needs.iter().flatten()).cloned().collect();
            if ask == plan::Ask::Always {
                ask = plan::Ask::ToBuild;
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
                r = project::vcpkg_sync(ctx, &p, &m, update_vcpkg, ask, &agreed);
            }
            if r.is_ok() {
                let before = m.source.clone();
                let mut synced = source::sync(ctx, &p, &mut m, &places, &find.or_vcpkg);
                if let Ok(failed) = &mut synced {
                    // Those that vcpkg can build as well.
                    let again: Vec<(String, String)> = failed.iter().filter_map(|(n, _)| Some((n.clone(), find.or_vcpkg.get(n)?.clone()))).collect();
                    for (n, port) in &again {
                        let _ = writeln!(ctx.stderr, "organic: {n} doesn't build from its own source; trying vcpkg");
                        m.remove(n);
                        m.set_in(project::VCPKG, port, "*");
                    }
                    if !again.is_empty() {
                        failed.retain(|(n, _)| !again.iter().any(|(a, _)| a == n));
                        r = m.write(&mpath).and_then(|_| project::vcpkg_sync(ctx, &p, &m, false, ask, &agreed));
                    }
                }
                match synced {
                    Ok(failed) => {
                        // The others stay.
                        let gone: Vec<&String> = failed.iter().map(|(n, _)| n).filter(|n| action == "add" && !in_source.contains(n)).collect();
                        for n in gone {
                            m.remove(n);
                        }
                        if m.source != before {
                            r = m.write(&mpath);
                        }
                        // One that another may need, but nobody asked for.
                        let (extra, failed): (Vec<_>, Vec<_>) = failed.into_iter().partition(|(n, _)| needed.contains(&n));
                        for (n, e) in extra {
                            let _ = writeln!(ctx.stderr, "organic: going on without {n}: {e}");
                        }
                        if !failed.is_empty() {
                            let why: Vec<String> = failed.iter().map(|(n, e)| format!("{n}: {e}")).collect();
                            let _ = writeln!(ctx.stderr, "organic: could not build {}", why.join("\norganic: could not build "));
                            return 1;
                        }
                    }
                    Err(e) => r = Err(e),
                }
            }
            // The ready-made ones came first here, to see which of them a gcc
            // can't use: they go again.
            let stopped = r.as_ref().is_err_and(|e| e == project::STOPPED);
            if stopped && action == "add" {
                if old.deps.is_empty() {
                    let _ = std::fs::remove_dir_all(p.env_dir());
                    if original.is_none() {
                        let _ = std::fs::remove_file(p.lock());
                    }
                } else {
                    let o = project::CondaOpts { refresh: false, update: None, command: "organic sync".into() };
                    let _ = project::conda_sync(&p, &old, &env, &cwd, &o, &project::Ui { err: std::sync::Mutex::new(&mut *ctx.stderr) });
                }
            }
            if stopped {
                r = Err("nothing was built".into());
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

/// Looks for a library on this PC before it is got from anywhere.
struct Here {
    kits: Option<Vec<onpc::Kit>>,
    /// Not wanted: another place was named, or it is for all projects.
    off: bool,
    family: Family,
    /// The project's build files, read for the versions they ask for.
    least: Option<scan::Scan>,
}

impl Here {
    /// `n` as it is installed here, its name in organic.toml, and the section and
    /// version to list it with there, if somebody has it for other PCs.
    #[allow(clippy::type_complexity)]
    fn take(&mut self, ctx: &mut qcore::Ctx, p: &project::Project, find: &mut Finder, n: &str) -> Option<(onpc::Kit, String, Option<(&'static str, String)>)> {
        if self.off || n.contains([':', '/', '[']) {
            return None;
        }
        let spec = conda::MatchSpec::parse(n);
        if !project::is_name(&spec.name) {
            return None;
        }
        let (env, family) = (ctx.env.to_vec(), self.family);
        let kits = self.kits.get_or_insert_with(|| onpc::kits(&env, family));
        let (kit, own, version) = onpc::find(kits, std::slice::from_ref(&spec.name)).map(|(k, n, v)| (k.clone(), n, v))?;
        let asked = spec.version_text.strip_prefix(">=").map(|v| v.split([',', ' ']).next().unwrap_or(v).to_string());
        let scan = self.least.get_or_insert_with(|| scan::scan(&p.root));
        let least = asked.or_else(|| scan.least_of(&[own.clone(), spec.name.clone()]).map(|v| v.to_string()));
        let at = qcore::display_path(&kit.root);
        let shown = if version.is_empty() { own.clone() } else { format!("{own} {version}") };
        // `1.3.*`, `==1.2` or `<2`: only if it is one of those.
        if !spec.version_text.starts_with(">=") && !spec.version.ok(&conda::Version::parse(&version)) {
            return None;
        }
        let spec_text = if spec.version_text.is_empty() { "*".to_string() } else { spec.version_text.clone() };
        let listed = find.conda().binary_search(&spec.name).is_ok() && !scan::python_packages(&find.chan, std::slice::from_ref(&spec.name)).contains(&spec.name);
        let other = if listed { Some((spec.name.clone(), scan::Source::CondaForge)) } else { find.known(&spec.name, &env) };
        let (name, listed) = match other {
            Some((r, scan::Source::CondaForge)) => (r, Some((project::DEPS, spec_text))),
            Some((r, _)) => (r, Some((project::VCPKG, "*".into()))),
            None => (spec.name, None),
        };
        match least.filter(|l| onpc::older(&version, l)) {
            Some(l) if listed.is_some() => {
                let _ = writeln!(ctx.stderr, "organic: {shown} is installed in {at}, but this project asks for {l} or newer: getting a newer one");
                return None;
            }
            Some(l) => {
                let _ = writeln!(ctx.stderr, "organic: {shown} is installed in {at}: using it, although this project asks for {l} or newer");
            }
            None => {
                let _ = writeln!(ctx.stderr, "organic: {shown} is installed in {at}: using it (--conda gets one from conda-forge)");
            }
        }
        Some((kit, name, listed))
    }
}

/// Finds out where a library comes from: conda-forge (ready-made), else
/// vcpkg, else what [`sources`] knows. The lists are read when needed.
struct Finder {
    chan: conda::Channel,
    conda: Option<Vec<String>>,
    vcpkg: Option<Vec<String>>,
    others: Option<sources::Indexes>,
    /// Libraries to build that others need: (need, by).
    needs: Vec<(String, String)>,
    /// The names to add are from the project's build files, not the user.
    guessed: bool,
    /// For the plan: who says where a library's source is, what the user typed
    /// for it, and the library that needs it.
    from: HashMap<String, String>,
    typed: HashMap<String, String>,
    needed_by: HashMap<String, String>,
    /// Built from their own source first, by vcpkg if that fails: its port.
    or_vcpkg: HashMap<String, String>,
}

/// Where qpsh puts programs under other names (see its envimport.rs).
pub fn bin_dir() -> std::path::PathBuf {
    conda::cache_root().join("bin")
}

const BUILD_FILES: &str = "this project's build files";

/// Names of the libraries in an order where each comes after those it needs.
fn needs_first(all: &[(String, String)], needs: &[(String, String)]) -> Vec<String> {
    fn put(n: &str, needs: &[(String, String)], depth: usize, out: &mut Vec<String>) {
        if out.iter().any(|x| x == n) || depth > needs.len() {
            return;
        }
        for (need, _) in needs.iter().filter(|(_, by)| by == n) {
            put(need, needs, depth + 1, out);
        }
        if !out.iter().any(|x| x == n) {
            out.push(n.to_string());
        }
    }
    let mut out = Vec::new();
    for (n, _) in all {
        put(n, needs, 0, &mut out);
    }
    out
}

type Places = HashMap<String, Vec<sources::Found>>;
/// Libraries to add next, and the one that needs them.
type Needs = Vec<(String, Option<String>)>;

impl Finder {
    /// Remember for the plan where the new entries of the manifest are from.
    fn note(&mut self, before: &project::Manifest, m: &project::Manifest, typed: &str, needed_by: Option<String>) {
        let had: std::collections::HashSet<&String> = [&before.deps, &before.vcpkg, &before.source].into_iter().flatten().map(|(n, _)| n).collect();
        let new = [&m.deps, &m.vcpkg, &m.source].into_iter().flatten().map(|(n, _)| n).filter(|n| !had.contains(n));
        for n in new {
            match &needed_by {
                Some(by) => self.needed_by.insert(n.clone(), by.clone()),
                None => self.typed.insert(n.clone(), typed.to_string()),
            };
        }
    }

    /// What `m` would add to `old`, and what of it would be built here.
    fn plan(&mut self, ctx: &mut qcore::Ctx, p: &project::Project, m: &project::Manifest, old: &project::Manifest, update: bool, places: &Places) -> Result<plan::Plan, String> {
        let new = |now: &[(String, String)], old: &[(String, String)]| now.iter().map(|(n, _)| n.clone()).filter(|n| !old.iter().any(|(k, _)| k == n)).collect::<Vec<_>>();
        let mut plan = plan::Plan { ready: new(&m.deps, &old.deps), elsewhere: project::from_elsewhere(p, m), ..Default::default() };
        plan.ready.retain(|n| !plan.elsewhere.iter().any(|(_, names)| names.contains(n)));
        for (name, spec) in source::todo(ctx, p, m) {
            let parsed = source::Spec::parse(&spec)?;
            let plain = |s: &str| s.split('#').next().unwrap_or("").to_string();
            let found = places.get(&name).map(|v| &v[..]).unwrap_or(&[]);
            let this = found.iter().find(|f| plain(&f.spec) == plain(&spec));
            // The place for a name of its own (`conan:zlib`), not a typed one.
            let typed = self.typed.get(&name).map(|t| t.rsplit_once(':').map_or(&t[..], |(_, n)| n)).map(|t| t.split(['<', '>', '=', ' ']).next().unwrap_or(t));
            plan.build.push(plan::Item {
                version: this.map_or_else(|| parsed.version(), |f| f.version.clone()),
                from: self.from.get(&name).cloned().unwrap_or_else(|| project::MANIFEST.into()),
                about: this.map(|f| f.about.clone()).unwrap_or_default(),
                typed: typed.filter(|t| !t.contains('/') && !t.is_empty() && *t != name).map(|t| t.to_string()),
                needed_by: self.needed_by.get(&name).cloned(),
                brings: Vec::new(),
                also: found.iter().filter(|f| plain(&f.spec) != plain(&spec)).map(|f| f.place.name()).collect(),
                name,
                spec,
            });
        }
        let vcpkg = new(&m.vcpkg, &old.vcpkg);
        let there = Family::ALL.iter().any(|f| p.vcpkg_dir(*f).exists());
        if !m.vcpkg.is_empty() && (update || !vcpkg.is_empty() || !there) {
            match project::vcpkg_plan(ctx, p, m, update)? {
                Some((asked, needed)) => (plan.vcpkg, plan.vcpkg_needs) = (asked, Some(needed)),
                None => plan.vcpkg = if there { vcpkg } else { m.vcpkg.iter().map(|(n, _)| n.clone()).collect() },
            }
        }
        if !plan.builds() {
            return Ok(plan);
        }
        if plan.build.iter().any(|i| i.spec.starts_with("conan:")) {
            self.others.get_or_insert_with(sources::Indexes::load);
        }
        plan::describe(&mut plan.build, &self.others.as_ref().map(|o| o.conan_versions()).unwrap_or_default());
        // A name with a typo that is something else somewhere.
        let typed: Vec<String> = plan.build.iter().map(|i| &i.name).chain(&plan.vcpkg).filter_map(|n| self.typed.get(n)).filter(|t| !t.contains([':', '/'])).map(|t| conda::MatchSpec::parse(t).name).collect();
        if !self.guessed && !typed.is_empty() {
            self.vcpkg(ctx.env);
            self.conda();
            let (conda, vcpkg) = (self.conda.as_deref().unwrap_or(&[]), self.vcpkg.as_deref().unwrap_or(&[]));
            // (A name that vcpkg has itself isn't one: what gets in there is reviewed.)
            for typed in typed.into_iter().filter(|t| vcpkg.binary_search(t).is_err()) {
                let like = plan::similar(&typed, conda.iter().filter(|c| c.starts_with("lib")).chain(vcpkg));
                if !like.is_empty() {
                    plan.similar.push((typed, like));
                }
            }
        }
        Ok(plan)
    }

    fn conda(&mut self) -> &[String] {
        let chan = &self.chan;
        self.conda.get_or_insert_with(|| chan.all_names().unwrap_or_default())
    }

    fn vcpkg(&mut self, env: &[(String, String)]) -> &[String] {
        self.vcpkg.get_or_insert_with(|| scan::vcpkg_ports(env))
    }

    /// What conda-forge or vcpkg call this library, if they have it.
    fn known(&mut self, n: &str, env: &[(String, String)]) -> Option<(String, scan::Source)> {
        self.vcpkg(env);
        self.conda();
        let (conda, vcpkg) = (self.conda.as_deref().unwrap_or(&[]), self.vcpkg.as_deref().unwrap_or(&[]));
        let found = scan::resolve_name(n, conda, vcpkg, &|names| scan::python_packages(&self.chan, names));
        found.map(|(r, from)| (if from == scan::Source::CondaForge { self.renamed(&r).unwrap_or(r) } else { r }, from))
    }

    /// `libNAME`, if conda-forge has both and NAME hasn't got a build for a year
    /// that the other has: packages were renamed to that (vulkan-headers).
    fn renamed(&self, n: &str) -> Option<String> {
        let new = format!("lib{n}");
        let all = self.conda.as_deref()?;
        if n.starts_with("lib") || all.binary_search(&new).is_err() || all.binary_search(&n.to_string()).is_err() {
            return None;
        }
        let last = |n: &str| self.chan.records(n).ok()?.iter().map(|r| r.timestamp).max();
        (last(&new)? > last(n)? + 365 * 86_400_000).then_some(new)
    }

    /// `organic add n`: put it in the manifest.
    fn add(&mut self, ctx: &mut qcore::Ctx, p: &project::Project, m: &mut project::Manifest, n: &str, vcpkg_flag: bool, places: &mut Places) -> Result<Needs, String> {
        // An address, or a package of a certain index.
        let (name, place) = match n.split_once('=') {
            Some((name, r)) if r.contains("://") || r.starts_with("conan:") => (Some(name.to_string()), r),
            _ => (None, n),
        };
        if place.contains("://") {
            let spec = source::Spec::parse(place)?;
            let name = name.unwrap_or_else(|| spec.name());
            self.from.insert(name.clone(), if self.guessed { BUILD_FILES } else { "the address you gave" }.into());
            return self.from_source(ctx, p, m, &name, spec.text());
        }
        for (prefix, index) in [("conan:", sources::Place::Conan), ("xmake:", sources::Place::Xmake), ("homebrew:", sources::Place::Homebrew), ("debian:", sources::Place::Debian)] {
            let Some(r) = place.strip_prefix(prefix) else { continue };
            if index == sources::Place::Conan && r.contains('/') {
                let name = name.unwrap_or_else(|| r.split('/').next().unwrap_or(r).to_string());
                self.from.insert(name.clone(), if self.guessed { BUILD_FILES } else { index.name() }.into());
                m.set_in(project::SOURCE, &name, place);
                return Ok(Vec::new());
            }
            let f = self.others.get_or_insert_with(sources::Indexes::load).find(&[r.to_string()], true).into_iter().find(|f| f.place == index).ok_or_else(|| format!("{} has no {r}", index.name()))?;
            return self.found(ctx, p, m, name.unwrap_or(f.name.clone()), vec![f], true, places);
        }
        // `portaudio[asio]`: with a part that only vcpkg can build in.
        if let Some((port, parts)) = project::with_features(n) {
            if self.vcpkg(ctx.env).binary_search(&port.to_string()).is_err() {
                return Err(format!("vcpkg has no {port}, and {parts} is its way to ask for optional parts of a library"));
            }
            m.set_in(project::VCPKG, port, parts);
            return Ok(Vec::new());
        }
        let mut ms = conda::MatchSpec::parse(n);
        if !project::is_name(&ms.name) {
            return Err(format!("bad package spec '{n}'"));
        }
        if !vcpkg_flag && !m.has(&ms.name) {
            self.conda();
            let all = self.conda.as_deref().unwrap_or(&[]);
            if let Some(real) = scan::conda_name(&ms.name, all) {
                // Not there, or taken by a Python package (boost, protobuf,
                // lz4).
                let python = || !m.deps.iter().any(|(n, _)| n == "python") && scan::python_packages(&self.chan, &[ms.name.clone()]).contains(&ms.name);
                if all.binary_search(&ms.name).is_err() || python() {
                    let _ = writeln!(ctx.stderr, "organic: {} is called {real} on {}", ms.name, m.channel);
                    ms.name = real;
                }
            }
        }
        if !vcpkg_flag && !m.has(&ms.name) {
            self.conda();
            if let Some(new) = self.renamed(&ms.name) {
                let _ = writeln!(ctx.stderr, "organic: {} isn't updated any more: {new} on {} is", ms.name, m.channel);
                ms.name = new;
            }
        }
        let mut spec = ms.version_text.trim_start_matches('=').to_string();
        if ms.version_text.starts_with('=') {
            spec = ms.version_text.clone();
        }
        if let Some(b) = &ms.build {
            spec = format!("{} {b}", if spec.is_empty() { "*" } else { &spec });
        }
        let is = |l: &[(String, String)]| l.iter().any(|(k, _)| *k == ms.name);
        // conda-forge first; without its list, let the solver say it.
        let on_conda = is(&m.deps) || { let all = self.conda(); all.is_empty() || all.binary_search(&ms.name).is_ok() };
        let mut from_vcpkg = vcpkg_flag || is(&m.vcpkg);
        if !from_vcpkg && is(&m.source) {
            return Ok(Vec::new());
        }
        if !from_vcpkg && !on_conda {
            from_vcpkg = self.vcpkg(ctx.env).binary_search(&ms.name).is_ok();
            // vcpkg always builds. A ready-made one is better.
            let real = if from_vcpkg { Some(ms.name.clone()) } else { self.known(&ms.name, ctx.env).filter(|(_, from)| *from == scan::Source::Vcpkg).map(|(r, _)| r) };
            if let Some(r) = real {
                if let Some(f) = self.ready_made(ctx, p, &[ms.name.clone(), r.clone()]) {
                    return self.found(ctx, p, m, ms.name.clone(), vec![f], false, places);
                }
                if let Some((own, twice)) = self.own_source(ctx, p, &[ms.name.clone(), r.clone()]) {
                    let _ = writeln!(ctx.stderr, "organic: {} isn't on {}. vcpkg would also build {twice}, which is ready-made there, so it is built from its own source", ms.name, m.channel);
                    self.or_vcpkg.insert(ms.name.clone(), r);
                    return self.found(ctx, p, m, ms.name.clone(), own, true, places);
                }
            }
            if from_vcpkg {
                let _ = writeln!(ctx.stderr, "organic: {} isn't on {}; trying vcpkg, which builds from source", ms.name, m.channel);
            } else if let Some((real, from)) = self.known(&ms.name, ctx.env) {
                let vcpkg = from == scan::Source::Vcpkg;
                let _ = writeln!(ctx.stderr, "organic: {} is called {real} {}", ms.name, if vcpkg { "in vcpkg, which builds from source".into() } else { format!("on {}", m.channel) });
                (ms.name, from_vcpkg) = (real, vcpkg);
            } else {
                if matches!(ms.name.as_str(), "autoconf" | "automake" | "libtool" | "autotools") {
                    if m.source.iter().any(|(n, _)| n == "autotools") {
                        return Ok(Vec::new());
                    }
                    self.from.insert("autotools".into(), "GNU".into());
                    m.set_in(project::SOURCE, "autotools", &source::Spec::Autotools.text());
                    return Ok(vec![("perl".into(), Some("autotools".into()))]);
                }
                let names = scan::other_names(&[ms.name.clone()]);
                // The project's build files may say where it is.
                let build = scan::scan(&p.root);
                if let Some((_, spec)) = build.declared.iter().find(|(n, _)| names.iter().any(|m| sources::norm(m) == sources::norm(n))) {
                    let _ = writeln!(ctx.stderr, "organic: {} isn't on {} or in vcpkg; this project's build files name {}", ms.name, m.channel, spec.split('#').next().unwrap_or(spec));
                    self.from.insert(ms.name.clone(), BUILD_FILES.into());
                    let r = self.from_source(ctx, p, m, &ms.name, spec.clone())?;
                    places.insert(ms.name.clone(), self.others.get_or_insert_with(sources::Indexes::load).find(&names, false));
                    return Ok(r);
                }
                let found = self.others.get_or_insert_with(sources::Indexes::load).find(&names, true);
                if found.is_empty() {
                    return Err(self.nobody(&ms.name, &m.channel));
                }
                // The version asked for here, else by the project's build.
                let least = spec.strip_prefix(">=").map(|v| v.split([',', ' ']).next().unwrap_or(v).to_string());
                let least = least.or_else(|| build.least_of(&names).map(|v| v.to_string()));
                let found = scan::new_enough(found, least.as_deref());
                let old = |v: &String| conda::Version::parse(&found[0].version).cmp(&conda::Version::parse(v)).is_lt();
                if let Some(v) = least.filter(old) {
                    let _ = writeln!(ctx.stderr, "organic: WARNING: {} {v} or newer is asked for, and nobody has one", ms.name);
                }
                if !spec.is_empty() && spec != "*" && !spec.starts_with(">=") {
                    let _ = writeln!(ctx.stderr, "organic: note: ignoring '{spec}' for {}: only its newest version is listed", ms.name);
                }
                return self.found(ctx, p, m, found[0].name.clone(), found, false, places);
            }
        }
        if from_vcpkg {
            if !spec.is_empty() && spec != "*" {
                let _ = writeln!(ctx.stderr, "organic: note: vcpkg versions come from its baseline (organic.lock); ignoring '{spec}' for {}", ms.name);
            }
            // (Its optional parts stay.)
            let parts = m.vcpkg.iter().find(|(k, _)| *k == ms.name).map_or("*".to_string(), |(_, v)| v.clone());
            m.set_in(project::VCPKG, &ms.name, &parts);
        } else {
            m.set(&ms.name, if spec.is_empty() { "*" } else { &spec });
        }
        Ok(Vec::new())
    }

    /// ConanCenter's package of one of these names, if it has that ready-made for
    /// the project's compiler, in a version that will do.
    fn ready_made(&mut self, ctx: &qcore::Ctx, p: &project::Project, names: &[String]) -> Option<sources::Found> {
        if toolchain::family_from(&p.root, &project::with_env_bin(p, ctx.env.to_vec())).0.mingw() {
            return None;
        }
        let names = scan::other_names(names);
        let least = scan::scan(&p.root).least_of(&names).map(|v| v.to_string());
        let index = self.others.get_or_insert_with(sources::Indexes::load);
        let mut found = index.find(&names, false);
        found.retain(|f| f.place == sources::Place::Conan);
        let f = scan::new_enough(found, least.as_deref()).into_iter().next()?;
        (!least.as_ref().is_some_and(|l| onpc::older(&f.version, l)) && sources::ready_made(&f, index.conan_list())).then_some(f)
    }

    /// Where the source of a library is that vcpkg has too, if vcpkg would build
    /// more than that library: what it needs, which conda-forge has ready-made
    /// (returned as text).
    fn own_source(&mut self, ctx: &qcore::Ctx, p: &project::Project, names: &[String]) -> Option<(Vec<sources::Found>, String)> {
        let (needs, home) = sources::port(names.last()?);
        let twice: Vec<String> = needs.into_iter().filter(|n| matches!(self.known(n, ctx.env), Some((_, scan::Source::CondaForge)))).collect();
        if twice.is_empty() {
            return None;
        }
        let names = scan::other_names(names);
        let least = scan::scan(&p.root).least_of(&names).map(|v| v.to_string());
        let index = self.others.get_or_insert_with(sources::Indexes::load);
        let mut found = index.find(&names, false);
        found.extend(index.of_repository(&home));
        found.retain(|f| f.place != sources::Place::Conan && !least.as_ref().is_some_and(|l| onpc::older(&f.version, l)));
        // An archive rather than a repository: no git is needed, and no autotools.
        if found.iter().any(|f| !f.spec.contains(".git@")) {
            found.retain(|f| !f.spec.contains(".git@"));
        }
        (!found.is_empty()).then(|| (found, if twice.len() > 3 { format!("{} and {} more", twice[..3].join(", "), twice.len() - 3) } else { twice.join(", ") }))
    }

    /// Neither conda-forge nor vcpkg have it, or the user chose the place: take
    /// the first of `found`.
    #[allow(clippy::too_many_arguments)]
    fn found(&mut self, ctx: &mut qcore::Ctx, p: &project::Project, m: &mut project::Manifest, name: String, found: Vec<sources::Found>, chosen: bool, places: &mut Places) -> Result<Needs, String> {
        let f = found[0].clone();
        if !project::is_name(&name) {
            return Err(format!("{}: not a library's name", f.place.name()));
        }
        // (ConanCenter's ready-made ones come before vcpkg.)
        let ready = !chosen && f.place == sources::Place::Conan && self.others.as_ref().is_some_and(|o| sources::ready_made(&f, o.conan_list()));
        let first = if chosen { String::new() } else { format!("{name} isn't on {}{}; ", m.channel, if ready { "" } else { " or in vcpkg" }) };
        let _ = writeln!(ctx.stderr, "organic: {first}{} has {} {}{}", f.place.name(), f.name, f.version, if ready { ", ready-made".into() } else if f.place == sources::Place::Conan { String::new() } else { format!(": {}", f.spec.split(['#', '?']).next().unwrap_or("")) });
        places.insert(name.clone(), found);
        self.from.insert(name.clone(), f.place.name().into());
        if f.place == sources::Place::Conan {
            m.set_in(project::SOURCE, &name, &f.spec);
            return Ok(Vec::new()); // Conan gets what it needs
        }
        if f.needs.is_empty() {
            return self.from_source(ctx, p, m, &name, f.spec);
        }
        m.set_in(project::SOURCE, &name, &f.spec);
        Ok(f.needs.iter().filter(|n| !scan::unix_only(n)).map(|n| (n.clone(), Some(name.clone()))).collect())
    }

    /// Get a library's source, and see what it can't be built without.
    fn from_source(&mut self, ctx: &mut qcore::Ctx, p: &project::Project, m: &mut project::Manifest, name: &str, mut spec: String) -> Result<Needs, String> {
        if !project::is_name(name) {
            return Err(format!("what should '{name}' be called? Use `organic add NAME={spec}`"));
        }
        let s = source::wants(ctx, p, name, &mut spec)?;
        m.set_in(project::SOURCE, name, &spec);
        let none = std::collections::HashSet::new();
        let rows = scan::rows(&s, &[], &[], &none, &scan::have(&p.root, ctx.env));
        let own = sources::norm(name);
        Ok(rows.into_iter().filter(|r| r.required && r.have.is_none() && sources::norm(&r.name) != own).map(|r| (r.name, Some(name.to_string()))).collect())
    }

    /// A library that another one needs. Without it that one may build all
    /// the same, so not finding it is no error.
    fn needed(&mut self, ctx: &mut qcore::Ctx, m: &mut project::Manifest, n: &str, by: &str, places: &mut Places) -> Result<Needs, String> {
        let known = self.known(n, ctx.env);
        let real = known.as_ref().map(|(r, _)| r.as_str()).unwrap_or(n);
        let alike = |l: &[(String, String)]| l.iter().any(|(k, _)| sources::norm(k) == sources::norm(real));
        if m.has(real) || alike(&m.source) {
            return Ok(Vec::new());
        }
        match known {
            Some((r, from)) => {
                let _ = writeln!(ctx.stderr, "organic: {by} needs {r}");
                m.set_in(if from == scan::Source::Vcpkg { project::VCPKG } else { project::DEPS }, &r, "*");
            }
            None => {
                let found = self.others.get_or_insert_with(sources::Indexes::load).find(&scan::other_names(&[n.to_string()]), false);
                let Some(f) = found.first().cloned() else {
                    let _ = writeln!(ctx.stderr, "organic: {by} may need {n}, which organic can't find");
                    return Ok(Vec::new());
                };
                if !project::is_name(&f.name) {
                    return Ok(Vec::new());
                }
                let _ = writeln!(ctx.stderr, "organic: {by} needs {}, from {}", f.name, f.place.name());
                places.insert(f.name.clone(), found);
                self.from.insert(f.name.clone(), f.place.name().into());
                m.set_in(project::SOURCE, &f.name, &f.spec);
                self.needs.push((f.name.clone(), by.to_string()));
                if f.place != sources::Place::Conan {
                    return Ok(f.needs.iter().filter(|n| !scan::unix_only(n)).map(|n| (n.clone(), Some(f.name.clone()))).collect());
                }
            }
        }
        Ok(Vec::new())
    }

    fn nobody(&self, n: &str, channel: &str) -> String {
        let mut s = format!("nobody has '{n}': {channel}, vcpkg, ConanCenter, xmake's repository, Homebrew, Debian");
        for (place, e) in self.others.iter().flat_map(|o| &o.failed) {
            s.push_str(&format!("\norganic: ({} couldn't be asked: {e})", place.name()));
        }
        let others = self.others.as_ref().map(|o| o.names()).unwrap_or_default();
        let like = plan::similar(n, self.conda.iter().flatten().filter(|c| c.starts_with("lib")).chain(self.vcpkg.iter().flatten()).chain(&others));
        if !like.is_empty() {
            s.push_str(&format!("\norganic: did you mean {}?", like.join(" or ")));
        }
        let hits = sources::github(n);
        if !hits.is_empty() {
            s.push_str("\norganic: repositories of that name on GitHub, where anyone can put anything; if one is right:");
            for (repo, stars, _, about) in hits.iter().take(3) {
                s.push_str(&format!("\n  organic add https://github.com/{repo}   ({stars} stars; {})", about.chars().take(60).collect::<String>()));
            }
        }
        s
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
    let (yes, names): (Vec<&String>, Vec<&String>) = args.iter().partition(|a| matches!(a.as_str(), "-y" | "--yes"));
    let Some(name) = names.first() else {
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
    if now == new && !(m.deps.is_empty() && m.vcpkg.is_empty()) { manage("sync", &yes.into_iter().cloned().collect::<Vec<_>>(), ctx) } else { 0 }
}

fn scan_cmd(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let (mut dir, mut add, mut ask) = (None, false, plan::Ask::Always);
    for a in args {
        match a.as_str() {
            "--add" => add = true,
            "-y" | "--yes" => ask = plan::Ask::Never,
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
    // vcpkg's port list only when conda-forge lacks some.
    let need_vcpkg = s.wants.iter().any(|w| scan::resolve(w, &conda_names, &[], &python).is_none());
    let ports = if need_vcpkg { scan::vcpkg_ports(ctx.env) } else { Vec::new() };
    let have = scan::have(&root, ctx.env);
    let mut rows = scan::rows(&s, &conda_names, &ports, &python, &have);
    // Is it on this PC, outside of what the project has?
    let family = toolchain::family_from(&p.root, &project::with_env_bin(&p, ctx.env.to_vec())).0;
    let kits = if rows.iter().any(|r| r.have.is_none()) { onpc::kits(ctx.env, family) } else { Vec::new() };
    let mut on_pc: Vec<(String, String, String)> = Vec::new();
    for r in rows.iter_mut().filter(|r| r.have.is_none()) {
        if let Some((k, own, v)) = onpc::find(&kits, &[r.names.clone(), vec![r.name.clone()]].concat()) {
            on_pc.push((r.name.clone(), v, format!("{own} in {}", qcore::display_path(&k.root))));
        }
    }
    let unread = scan::look_elsewhere(&mut rows, &s);
    let rel: Vec<String> = s.files.iter().map(|f| f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/")).collect();
    let shown = if rel.len() > 4 { format!("{} and {} more", rel[..4].join(", "), rel.len() - 4) } else { rel.join(", ") };
    let _ = writeln!(out, "Read {shown}.");
    let _ = writeln!(out);
    let w = rows.iter().map(|r| r.name.len()).max().unwrap_or(8).clamp(8, 24);
    let any_required = rows.iter().any(|r| r.required);
    let _ = writeln!(out, "  {}{:<w$}  {:<10} {:<12} asked for by", if any_required { "  " } else { "" }, "library", "here", "organic add");
    for r in &rows {
        let pc = on_pc.iter().find(|(n, ..)| *n == r.name);
        let here = match &r.have {
            Some(v) if !v.is_empty() => v.clone(),
            Some(_) => "yes".into(),
            None => pc.map(|(_, v, _)| if v.is_empty() { "yes".into() } else { v.clone() }).unwrap_or("missing".into()),
        };
        let from = match (&r.have, &r.source) {
            (Some(_), _) => "",
            _ if pc.is_some() => "this PC",
            (None, Some(scan::Source::CondaForge)) => "conda-forge",
            (None, Some(scan::Source::Vcpkg)) => "vcpkg",
            (None, Some(scan::Source::Elsewhere(place, _))) => match place {
                sources::Place::Project => "the project",
                sources::Place::Conan => "Conan",
                _ => "its source",
            },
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
    if !on_pc.is_empty() {
        let _ = writeln!(out, "\nInstalled on this PC (`organic add` uses them, without getting another):");
        for (_, _, at) in &on_pc {
            let _ = writeln!(out, "  {at}");
        }
    }
    // Older than the build files ask for: worth a word, not a stop.
    let mut old = Vec::new();
    for r in &rows {
        let pc = on_pc.iter().find(|(n, ..)| *n == r.name);
        let here = r.have.as_ref().or(pc.map(|(_, v, _)| v));
        let names = [r.names.clone(), vec![r.name.clone()]].concat();
        if let (Some(h), Some(l)) = (here, s.least_of(&names)) {
            if onpc::older(h, l) {
                old.push(format!("  {} {h} is here, the project asks for {l} or newer: `organic {}` gets it", r.name, if r.have.is_some() { format!("update {}", r.name) } else { format!("add {}", r.name) }));
            }
        }
    }
    if !old.is_empty() {
        let _ = writeln!(out, "\nOlder than this project asks for:\n{}", old.join("\n"));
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
        let _ = writeln!(out, "Nobody has these (conda-forge, vcpkg, ConanCenter, xmake, Homebrew, Debian): {}", unknown.join(", "));
        let _ = writeln!(out, "  `organic search NAME` looks on GitHub too. ORGANIC_PREFIX=folder uses one you built yourself.");
    }
    for e in &unread {
        let _ = writeln!(out, "Couldn't be asked: {e}");
    }
    let fetched: Vec<&str> = s.declared.iter().map(|(n, _)| n.as_str()).filter(|n| !rows.iter().any(|r| sources::norm(&r.name) == sources::norm(n))).collect();
    if !fetched.is_empty() {
        let _ = writeln!(out, "Its build files can get these themselves: {}", fetched.join(", "));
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
        // Those whose address only the project knows.
        let args: Vec<String> = req
            .iter()
            .map(|n| match rows.iter().find(|r| r.name == *n).and_then(|r| r.source.clone()) {
                Some(scan::Source::Elsewhere(sources::Place::Project, spec)) => format!("{n}={spec}"),
                _ => n.clone(),
            })
            .collect();
        return manage_asking("add", &args, ask, ctx);
    }
    0
}

/// The formats of `organic report`: option, end of a file's name.
const FORMATS: &[(&str, &str)] = &[("html", ".html"), ("html", ".htm"), ("cyclonedx", ".cdx.json"), ("cyclonedx", "bom.json"), ("spdx", ".spdx.json"), ("json", ".json"), ("dot", ".dot"), ("dot", ".gv"), ("mermaid", ".mmd"), ("mermaid", ".mermaid")];

fn report_cmd(tree: bool, args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let cmd = if tree { "tree" } else { "report" };
    let (mut format, mut names, mut project_name, mut global) = (None, Vec::new(), None, false);
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "-g" | "--global" => global = true,
            "-h" | "--help" => {
                let _ = ctx.stdout.write_all(HELP.as_bytes());
                return 0;
            }
            "--name" if !tree => project_name = rest.next().cloned(),
            a if !tree && a.strip_prefix("--name=").is_some() => project_name = a.strip_prefix("--name=").map(str::to_string),
            a if !tree && a.strip_prefix("--").is_some_and(|o| FORMATS.iter().any(|f| f.0 == o)) => format = FORMATS.iter().find(|f| a.ends_with(f.0) && a.len() == f.0.len() + 2).map(|f| f.0),
            a if a.starts_with('-') && a != "-" => {
                let _ = writeln!(ctx.stderr, "organic: {cmd}: unknown option {a} (see `organic help`)");
                return 2;
            }
            _ => names.push(a.clone()),
        }
    }
    let file = if tree { None } else { names.first().filter(|f| *f != "-") };
    if !tree && names.len() > 1 {
        let _ = writeln!(ctx.stderr, "organic: report: one file, please: {}", names.join(" "));
        return 2;
    }
    let format = format.or_else(|| file.and_then(|f| FORMATS.iter().find(|x| f.to_ascii_lowercase().ends_with(x.1)).map(|x| x.0)));
    if !tree && format.is_none() {
        let _ = writeln!(ctx.stderr, "organic: report: as what? Name a file that ends in .html, .cdx.json, .spdx.json, .json, .dot or .mmd, for example `organic report sbom.cdx.json`.");
        return 2;
    }
    let p = project::find(ctx.cwd, global, None);
    // Its own libraries, not those that this PC has for all projects.
    let (own, others): (Vec<Prefix>, Vec<Prefix>) = detect(ctx.cwd, ctx.env).into_iter().partition(|x| match &x.kind {
        Kind::Conda | Kind::VcpkgClassic | Kind::Explicit => false,
        Kind::Installed { .. } => !global,
        _ => x.root.starts_with(&p.root),
    });
    for x in untrusted(ctx.cwd, ctx.env) {
        let _ = writeln!(ctx.stderr, "organic: leaving out {} ({UNTRUSTED})", rel(&x.root, ctx.cwd));
    }
    for x in others.iter().filter(|x| !tree && x.kind != Kind::Global) {
        let _ = writeln!(ctx.stderr, "organic: leaving out {} ({}): it isn't this project's own", rel(&x.root, ctx.cwd), x.source);
    }
    let mut r = report::read(&p, &own);
    if let Some(n) = project_name {
        r.project = n;
    }
    if r.libs.is_empty() && r.missing.is_empty() {
        let _ = writeln!(ctx.stderr, "organic: {cmd}: no libraries are installed for {} (`organic add` does that)", rel(&p.root, ctx.cwd));
        return 1;
    }
    if !r.missing.is_empty() {
        let _ = writeln!(ctx.stderr, "organic: {cmd}: not installed here, so without what they need: {} (`organic sync` gets them)", r.missing.join(", "));
    }
    if tree {
        let mut only = Vec::new();
        for n in &names {
            match r.libs.iter().position(|l| l.name.eq_ignore_ascii_case(n)) {
                Some(i) => only.push(i),
                None => {
                    let _ = writeln!(ctx.stderr, "organic: tree: {n} isn't one of this project's packages");
                    return 1;
                }
            }
        }
        let _ = ctx.stdout.write_all(r.tree(&only).as_bytes());
        return 0;
    }
    // (The same file for the same libraries, where a build sets this.)
    let now = getenv(ctx.env, "SOURCE_DATE_EPOCH").and_then(|v| v.parse().ok()).unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    let text = match format {
        Some("html") => page::page(&r),
        Some("cyclonedx") => r.cyclonedx(now),
        Some("spdx") => r.spdx(now),
        Some("dot") => r.dot(),
        Some("mermaid") => r.mermaid(),
        _ => r.json(),
    };
    let done = match file {
        Some(f) => std::fs::write(qcore::resolve(ctx.cwd, f), text),
        None => ctx.stdout.write_all(text.as_bytes()),
    };
    if let Err(e) = done {
        let _ = writeln!(ctx.stderr, "organic: {}: {}", file.map_or("standard output", |f| f), qcore::strerror(&e));
        return 1;
    }
    if let Some(f) = file {
        let _ = writeln!(ctx.stderr, "organic: {} package{} in {f}", r.libs.len(), if r.libs.len() == 1 { "" } else { "s" });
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
    let ix = sources::Indexes::load();
    let hits = ix.search(&term);
    if !hits.is_empty() {
        let _ = writeln!(ctx.stdout, "\nelsewhere (ConanCenter's packages; the others' sources, built here):");
        for f in hits.iter().take(20) {
            let (index, add) = match f.place {
                sources::Place::Conan => ("ConanCenter", format!("conan:{}", f.name)),
                sources::Place::Xmake => ("xmake", format!("xmake:{}", f.name)),
                sources::Place::Homebrew => ("Homebrew", format!("homebrew:{}", f.name)),
                _ => ("Debian", format!("debian:{}", f.name)),
            };
            let _ = writeln!(ctx.stdout, "  {add:<30} {:<14} {}", f.version, [index, &f.license, &f.about].iter().filter(|s| !s.is_empty()).map(|s| s.to_string()).collect::<Vec<_>>().join(", "));
        }
        if hits.len() > 20 {
            let _ = writeln!(ctx.stdout, "  ... and {} more", hits.len() - 20);
        }
    }
    for (p, e) in &ix.failed {
        let _ = writeln!(ctx.stderr, "organic: {} couldn't be asked: {e}", p.name());
    }
    let repos = sources::github(&term);
    if !repos.is_empty() {
        let _ = writeln!(ctx.stdout, "\nGitHub (anyone can put anything there; `organic add https://github.com/OWNER/NAME`):");
        for (repo, stars, language, about) in repos {
            let _ = writeln!(ctx.stdout, "  {repo:<30} {:<14} {}{about}", format!("{stars} stars"), if language.is_empty() { String::new() } else { format!("{language}, ") });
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
        if let Some(f) = sources::Indexes::load().find(&scan::other_names(&[name.to_lowercase()]), false).first() {
            let _ = writeln!(ctx.stdout, "{} {} (from {})", f.name, f.version, f.place.name());
            let needs = f.needs.join(", ");
            for (k, v) in [("about", &f.about), ("license", &f.license), ("source", &f.spec), ("needs", &needs)] {
                if !v.is_empty() {
                    let _ = writeln!(ctx.stdout, "  {k:<9} {v}");
                }
            }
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
    let _ = writeln!(out, "  license   {}", value::plain_text(&r.license));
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
    fn needs_come_first() {
        let pairs = |s: &str| s.split(' ').map(|p| p.split_once('<').unwrap_or((p, ""))).map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert_eq!(super::needs_first(&pairs("a b c d"), &pairs("b<a c<b c<a")).join(" "), "c b a d");
        // Two that need each other don't hang it.
        assert_eq!(super::needs_first(&pairs("a b"), &pairs("b<a a<b")).len(), 2);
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
