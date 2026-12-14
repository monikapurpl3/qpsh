//! organic: one view over the native, MSVC-compatible library ecosystems
//! (vcpkg, conda-forge via conda or pixi, explicit prefixes), so that
//! `./configure`, CMake, make and compilers find libraries without setup.
//!
//! This crate provides the `organic` command, a pkgconf-compatible
//! `pkg-config`, and the prefix detection qpsh uses to set PATH, INCLUDE,
//! LIB, PKG_CONFIG_PATH and CMAKE_PREFIX_PATH when you enter a project.

pub mod pc;
pub mod prefix;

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

  organic              show the library prefixes this directory uses
  organic list         packages (pkg-config modules) in those prefixes
  organic which NAME   where NAME comes from, with its flags
  organic env [--sh|--cmd|--pwsh]
                       commands that set PATH, INCLUDE, LIB, PKG_CONFIG_PATH
                       and CMAKE_PREFIX_PATH for other shells
  organic pkg-config ARGS...
                       same as pkg-config

Prefixes come from, nearest project first: .pixi/envs/<env>, vcpkg.json
with vcpkg_installed/<triplet> (next to it or in a build directory), then
CONDA_PREFIX, VCPKG_ROOT/installed/<triplet>, and ORGANIC_PREFIX (a ;-list).
qpsh applies them when you cd into a project (ORGANIC_AUTO=0 turns that off).
";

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
    let cur = getenv(env, "PKG_CONFIG_PATH").map(prefix::split_list).unwrap_or_default();
    let dirs = p.pkgconfig_dirs();
    !dirs.is_empty() && dirs.iter().all(|d| cur.iter().any(|c| prefix::same_path(Path::new(c), d)))
}

pub fn organic_main(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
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
                let n = count_pc(p);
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
            let style = args.get(2).map(|s| s.as_str()).unwrap_or("--sh");
            let ps = detect(cwd, env);
            let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
            for (var, add) in entries(&ps) {
                if add.is_empty() {
                    continue;
                }
                let (val, added) = prepend(getenv(env, var), &add);
                if added.is_empty() {
                    continue;
                }
                let _ = match style {
                    "--cmd" => writeln!(out, "set \"{var}={val}\""),
                    "--pwsh" | "--powershell" => writeln!(out, "$env:{var} = '{}'", val.replace('\'', "''")),
                    _ => writeln!(out, "export {var}='{}'", val.replace('\'', "'\\''")),
                };
            }
            0
        }
        other => {
            let _ = writeln!(ctx.stderr, "organic: unknown command '{other}' (try `organic help`)");
            2
        }
    }
}
