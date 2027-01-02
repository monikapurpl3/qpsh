//! The `[source]` libraries: those neither conda-forge nor vcpkg has. Each
//! entry says where the library comes from: `conan:NAME/VERSION` is
//! ConanCenter's, which its own client downloads or builds; an address is
//! the library's source, built here with its own CMake, Meson, configure or
//! make. Both end up in one prefix for each family of compilers, with a list
//! of the files of each library in `.packages`.

use crate::conda::build_root;
use crate::net;
use crate::project::{self, sq, Manifest, Project};
use crate::sources::Found;
use crate::toolchain::{self, Family};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const PACKAGES: &str = ".packages";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spec {
    /// `conan:zlib/1.3.1`
    Conan(String),
    /// `gnu:autotools`: autoconf, automake and libtool.
    Autotools,
    /// `https://example.org/x-1.0.tar.gz#sha256=...`
    Archive { url: String, sha256: String },
    /// `https://example.org/x.git@v1.0#commit=...`
    Git { url: String, tag: String, commit: String },
}

impl Spec {
    /// The hash or the commit is empty when it isn't known yet.
    pub fn parse(s: &str) -> Result<Spec, String> {
        let s = s.trim();
        if let Some(r) = s.strip_prefix("conan:") {
            return Ok(Spec::Conan(r.to_string()));
        }
        if s == "gnu:autotools" {
            return Ok(Spec::Autotools);
        }
        let (rest, pin) = s.split_once('#').unwrap_or((s, ""));
        if !rest.starts_with("https://") {
            return Err(format!("{s}: not an https:// address"));
        }
        let hex = |v: &str, n: usize| v.len() == n && v.bytes().all(|c| c.is_ascii_hexdigit());
        let (path, tag) = match rest.rsplit_once('@') {
            Some((p, t)) if p.len() > 8 && !t.contains(':') && p[8..].contains('/') => (p, t),
            _ => (rest, ""),
        };
        let host_path: Vec<&str> = path[8..].trim_end_matches('/').split('/').collect();
        // The page of a repository.
        let forge = matches!(host_path[0], "github.com" | "gitlab.com" | "codeberg.org" | "bitbucket.org") && host_path.len() == 3;
        if path.ends_with(".git") || forge || !tag.is_empty() {
            let commit = pin.strip_prefix("commit=").unwrap_or("");
            if !commit.is_empty() && !hex(commit, 40) {
                return Err(format!("{s}: a commit has 40 hexadecimal digits"));
            }
            if tag.starts_with('-') {
                return Err(format!("{s}: not a tag"));
            }
            let url = path.trim_end_matches('/');
            let url = if forge && !url.ends_with(".git") { format!("{url}.git") } else { url.to_string() };
            return Ok(Spec::Git { url, tag: tag.to_string(), commit: commit.to_ascii_lowercase() });
        }
        let sha256 = pin.strip_prefix("sha256=").unwrap_or("");
        if !pin.is_empty() && !hex(sha256, 64) {
            return Err(format!("{s}: expected #sha256= and 64 hexadecimal digits"));
        }
        Ok(Spec::Archive { url: rest.to_string(), sha256: sha256.to_ascii_lowercase() })
    }

    pub fn text(&self) -> String {
        let pin = |k: &str, v: &str| if v.is_empty() { String::new() } else { format!("#{k}={v}") };
        match self {
            Spec::Conan(r) => format!("conan:{r}"),
            Spec::Autotools => "gnu:autotools".into(),
            Spec::Archive { url, sha256 } => format!("{url}{}", pin("sha256", sha256)),
            Spec::Git { url, tag, commit } => format!("{url}{}{}", if tag.is_empty() { String::new() } else { format!("@{tag}") }, pin("commit", commit)),
        }
    }

    /// What to call the library when nobody said: the repository's or the
    /// archive's name.
    pub fn name(&self) -> String {
        let last = |u: &str| u.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        match self {
            Spec::Conan(r) => r.split('/').next().unwrap_or(r).to_string(),
            Spec::Autotools => "autotools".into(),
            Spec::Git { url, .. } => last(url).trim_end_matches(".git").to_ascii_lowercase(),
            Spec::Archive { url, .. } => {
                // github.com/O/R/archive/refs/tags/v1.tar.gz: R
                let mut parts = url.split('/').skip(4);
                let file = last(url).to_ascii_lowercase();
                let named = if url.contains("/archive/") { parts.next().unwrap_or("").to_ascii_lowercase() } else { file };
                let cut = named.char_indices().find(|(i, c)| *i > 0 && c.is_ascii_digit() && matches!(named.as_bytes()[i - 1], b'-' | b'_' | b'v')).map_or(named.len(), |(i, _)| i);
                let n = if cut < named.len() { named[..cut].trim_end_matches('v').trim_end_matches(['-', '_']) } else { named.split(".tar").next().unwrap_or(&named).trim_end_matches(".zip").trim_end_matches(".tgz") };
                n.to_string()
            }
        }
    }

    /// Its version, as far as the address tells.
    pub fn version(&self) -> String {
        // The number with the most parts: `argtable-2.13/argtable2-13.tar.gz`,
        // `vid.obe.1.7.0`.
        let of = |s: &str| {
            let b = s.as_bytes();
            let starts = (0..b.len()).filter(|&i| b[i].is_ascii_digit() && (i == 0 || matches!(b[i - 1], b'-' | b'_' | b'v' | b'/') || b[i - 1] == b'.' && (i < 2 || b[i - 2].is_ascii_alphabetic())));
            let mut best = String::new();
            for i in starts {
                let v: String = s[i..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                let v = v.trim_end_matches('.');
                if best.is_empty() || v.matches('.').count() > best.matches('.').count() {
                    best = v.to_string();
                }
            }
            best
        };
        let v = match self {
            Spec::Conan(r) => r.split('/').nth(1).unwrap_or("").to_string(),
            Spec::Autotools => AUTOTOOLS[0].0.trim_start_matches("autoconf-").to_string(),
            Spec::Git { tag, .. } => of(tag),
            Spec::Archive { url, .. } => {
                let mut parts = url.rsplit('/');
                of(&format!("{}/{}", parts.next().unwrap_or(""), parts.next().unwrap_or("")))
            }
        };
        if v.is_empty() { "0".into() } else { v }
    }
}

// ------------------------------------------------------------ what's there

/// The libraries in a prefix and what they were made from. Their lists start with that, and
/// after a tab the licence, if it was found.
pub fn installed(root: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(root.join(PACKAGES)).into_iter().flatten().flatten().filter_map(|e| {
        let t = std::fs::read_to_string(e.path()).ok()?;
        Some((e.file_name().to_string_lossy().into_owned(), t.lines().next()?.split('\t').next()?.to_string()))
    }).collect();
    v.sort();
    v
}

/// The licence that was noted for one of them; empty if none was.
pub fn license(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(PACKAGES).join(name)).ok().and_then(|t| Some(t.lines().next()?.split_once('\t')?.1.to_string())).unwrap_or_default()
}

/// The licence in ConanCenter's recipe: `license = "MIT"`. Several (`("MIT", "Zlib")`) may
/// all count or be a choice, which it doesn't say.
fn license_of_recipe(t: &str) -> String {
    let Some(v) = t.split("\n    license = ").nth(1) else { return String::new() };
    let v = match v.chars().next() {
        Some('(') => v.split(')').next(),
        Some('[') => v.split(']').next(),
        _ => v.lines().next(),
    };
    quoted(v.unwrap_or("")).join(", ")
}

/// That of a Meson project: `project('x', 'c', license: 'ISC')`.
fn license_of_meson(t: &str) -> String {
    let Some(call) = t.split("project(").nth(1) else { return String::new() };
    // (Up to the end of the call, as far as its strings have no parentheses.)
    let call = call.split(')').next().unwrap_or("");
    let Some(v) = call.split("license:").nth(1).or_else(|| call.split("license :").nth(1)) else { return String::new() };
    let v = v.trim_start();
    let end = if v.starts_with('[') { v.find(']') } else { v.find([',', '\n']) };
    quoted(&v[..end.unwrap_or(v.len())]).join(", ")
}

/// The strings in a piece of Python or Meson.
fn quoted(t: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(i) = rest.find(['"', '\'']) {
        let q = rest[i..].chars().next().unwrap_or('"');
        let Some((s, more)) = rest[i + 1..].split_once(q) else { break };
        out.push(s.trim());
        rest = more;
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The library that a file in one of organic's folders belongs to.
pub fn owner(file: &Path) -> Option<String> {
    let listed = |dir: PathBuf, name: &dyn Fn(&str) -> Option<String>, line: &str| {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
            let n = name(&e.file_name().to_string_lossy())?;
            std::fs::read_to_string(e.path()).ok().filter(|t| t.contains(line)).map(|_| n)
        })
    };
    file.ancestors().skip(1).find_map(|root| {
        let rel = show(file.strip_prefix(root).ok()?);
        if root.join(PACKAGES).is_dir() {
            return installed(root).into_iter().map(|(n, _)| n).find(|n| files_of(root, n).contains(&rel));
        }
        if root.join("conda-meta").is_dir() {
            // zlib-1.3.2-h1_0.json
            return listed(root.join("conda-meta"), &|f| Some(f.strip_suffix(".json")?.rsplitn(3, '-').nth(2)?.to_string()), &format!("\"{rel}\""));
        }
        // (fdk-aac_2.0.3_x64-windows.list)
        listed(root.join("vcpkg").join("info"), &|f| Some(f.strip_suffix(".list")?.split('_').next()?.to_string()), &format!("{rel}\n"))
    })
}

pub(crate) fn files_of(root: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(PACKAGES).join(name)).map(|t| t.lines().skip(1).map(|l| l.to_string()).collect()).unwrap_or_default()
}

/// Take a library out of its prefix, except what another one has too.
fn uninstall(root: &Path, name: &str) {
    let others: Vec<String> = installed(root).iter().filter(|(n, _)| n != name).flat_map(|(n, _)| files_of(root, n)).collect();
    for f in files_of(root, name).iter().filter(|f| !others.contains(f)) {
        let p = root.join(f);
        let _ = std::fs::remove_file(&p);
        // Folders that are empty now.
        for d in p.ancestors().skip(1).take_while(|d| *d != root && d.starts_with(root)) {
            if std::fs::remove_dir(d).is_err() {
                break;
            }
        }
    }
    let _ = std::fs::remove_file(root.join(PACKAGES).join(name));
}

/// All files under `dir`, as paths from there with `/`.
fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, rel)) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((e.path(), format!("{name}/"))),
                Ok(_) => out.push(name),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

fn show(p: &Path) -> String {
    qcore::display_path(p)
}

/// `C:/x` as `/c/x`.
fn posix(p: &str) -> String {
    match p.split_once(":/") {
        Some((d, rest)) if d.len() == 1 => format!("/{}/{rest}", d.to_ascii_lowercase()),
        _ => p.to_string(),
    }
}

fn ext<'a>(f: &'a str, e: &str) -> Option<&'a str> {
    let at = f.len().checked_sub(e.len())?;
    f.get(at..)?.eq_ignore_ascii_case(e).then(|| &f[..at])
}

fn is_lib(f: &str) -> bool {
    (ext(f, ".lib").is_some() || ext(f, ".a").is_some()) && !f.contains("CMakeFiles/")
}

/// Something to install a package for.
fn useful(f: &str) -> bool {
    is_lib(f) || f.starts_with("include/") || f.starts_with("bin/")
}

// ------------------------------------------------------------ building

/// A build: where it happens, for which compilers, with what environment.
struct Build<'a, 'b> {
    ctx: &'a mut qcore::Ctx<'b>,
    family: Family,
    work: PathBuf,
    /// Commands that set the environment, for the start of each script.
    setup: String,
    path: Vec<PathBuf>,
    /// The environment, for finding programs: PATH without the folders of gccs that aren't
    /// the one in use. CMake looks for libraries next to every folder of PATH, and those
    /// have some of their own (Strawberry Perl's).
    env: Vec<(String, String)>,
    /// The source has a configure script or a makefile and nothing else.
    unix: bool,
    /// vcpkg can build it as well, if its own source is for Unix only.
    elsewhere: bool,
    /// Something has pointed to the log.
    keep_log: bool,
    /// What the recipe or the source itself says its licence is.
    license: String,
}

impl Build<'_, '_> {
    fn say(&mut self, s: &str) {
        let _ = writeln!(self.ctx.stderr, "organic: {s}");
    }

    fn inst(&self) -> PathBuf {
        self.work.join("i")
    }

    fn log(&self) -> PathBuf {
        self.work.join("log.txt")
    }

    /// Run a script in the folder of the build. What it prints goes to the
    /// log; on a terminal its last line shows what it is doing.
    fn run(&mut self, script: &str) -> Result<(), String> {
        let path: String = self.path.iter().map(|d| format!("export PATH=\"$PATH;\"{}\n", sq(&show(d)))).collect();
        let cmd = format!("{{ cd {} || exit\n{path}{}\n{script}\n}} </dev/null 2>&1", sq(&show(&self.work)), self.setup);
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.log()).map_err(|e| format!("{}: {e}", show(&self.log())))?;
        let _ = writeln!(log, "\n==> {}", script.trim());
        let _ = self.ctx.stdout.flush();
        let tty = self.ctx.host.is_tty(2);
        let width = self.ctx.host.term_width().unwrap_or(80).max(20) - 1;
        let mut out = self.ctx.host.popen_read(&cmd).map_err(|e| e.to_string())?;
        let (mut buf, mut line) = (vec![0u8; 16384], Vec::<u8>::new());
        let mut shown = std::time::Instant::now();
        while let Ok(n @ 1..) = out.read(&mut buf) {
            let _ = log.write_all(&buf[..n]);
            if !tty {
                continue;
            }
            line.extend_from_slice(&buf[..n]);
            if let Some(end) = line.iter().rposition(|&c| c == b'\n') {
                let start = line[..end].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
                if shown.elapsed().as_millis() > 60 {
                    let t: String = String::from_utf8_lossy(&line[start..end]).chars().filter(|c| !c.is_control()).take(width).collect();
                    let _ = write!(self.ctx.stderr, "\r{t}\x1b[K");
                    shown = std::time::Instant::now();
                }
                line.drain(..=end);
            }
        }
        if tty {
            let _ = write!(self.ctx.stderr, "\r\x1b[K");
        }
        match out.wait() {
            _ if qcore::interrupted() => Err("interrupted".into()),
            0 => Ok(()),
            st => Err(format!("exit status {st}")),
        }
    }

    /// A program for the build: from PATH, else from conda-forge into a
    /// folder of organic's. It ends up on the script's PATH.
    fn tool(&mut self, name: &str) -> Result<PathBuf, String> {
        if let Some(p) = toolchain::find_program(&self.env, name) {
            return Ok(p);
        }
        let bin = tool(self.ctx, name, name)?;
        if !self.path.contains(&bin) {
            self.path.push(bin.clone());
        }
        Ok(bin.join(format!("{name}.exe")))
    }

    /// `uv tool run`, for the build tools written in Python.
    fn uv(&mut self) -> Result<String, String> {
        let uv = self.tool("uv")?;
        // Our own keeps to our folder.
        let ours = uv.starts_with(crate::conda::cache_root());
        let home = build_root().with_file_name("uv");
        let own = if ours { ["CACHE", "PYTHON_INSTALL", "TOOL"].iter().map(|k| format!("UV_{k}_DIR={} ", sq(&show(&home.join(k.to_lowercase()))))).collect() } else { String::new() };
        Ok(format!("{own}{} tool run --quiet", sq(&show(&uv))))
    }
}

/// The folder of a program that organic gets from conda-forge for itself.
/// `package` has it.
fn tool(ctx: &mut qcore::Ctx, package: &str, name: &str) -> Result<PathBuf, String> {
    let root = crate::conda::cache_root().join("tools").join(package);
    let p = Project { root: root.clone(), backend: project::Backend::Conda, global: true };
    let env_dir = p.env_dir();
    // Perl's own folder first: it has the DLL that the copy in Library/bin
    // lacks.
    let found = || [env_dir.join("bin"), env_dir.join("Library").join("bin"), env_dir.join("Scripts")].into_iter().find(|d| d.join(format!("{name}.exe")).is_file() || d.join(name).is_file());
    if let Some(d) = found() {
        return Ok(d);
    }
    let _ = writeln!(ctx.stderr, "organic: {name} isn't on PATH; getting it from conda-forge into {}", show(&root));
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", show(&root)))?;
    let mut m = Manifest::read(&root.join(project::MANIFEST));
    m.set(package, "*");
    let env = ctx.env.to_vec();
    let cwd = ctx.cwd.to_path_buf();
    let ui = project::Ui { err: std::sync::Mutex::new(&mut *ctx.stderr) };
    project::conda_sync(&p, &m, &env, &cwd, &project::CondaOpts { refresh: false, update: None, command: format!("organic (needs {name})") }, &ui)?;
    found().ok_or_else(|| format!("conda-forge's {package} has no {name}"))
}

/// GNU's autoconf, automake and libtool, for sources that come without a
/// `configure`: nobody has them for Windows, but they are only scripts.
/// Built once into organic's cache, with qpsh's m4 and conda-forge's Perl.
const AUTOTOOLS: [(&str, &str, &str); 3] = [
    ("autoconf-2.72", "ba885c1319578d6c94d46e9b0dceb4014caafe2490e437a0dbca3f270a223f5a", "make install"),
    ("automake-1.17", "8920c1fc411e13b90bf704ef9db6f29d540e76d232cb3b2c9f4dc4cc599bd990", "make install"),
    // Without its library.
    ("libtool-2.5.4", "f81f5860666b0bc7d84baddefa60d1cb9fa6fceb2398cc3baca6afaa60266675", "make libtoolize install-data-local"),
];

/// Commands that put the autotools first on the script's PATH.
fn autotools(b: &mut Build, configure_ac: &str, why: &str) -> Result<String, String> {
    let perl = tool(b.ctx, "perl", "perl")?;
    let root = crate::conda::cache_root().join("tools").join("autotools");
    // libtoolize looks for a file named m4, which qpsh has only when installed,
    // automake for a shell for its own tests, and libtool for an awk, which
    // may be Git's and start Git's shell.
    let mut setup = format!("export M4='/usr/bin/env m4' AWK=awk AM_TEST_RUNNER_SHELL=/bin/sh PATH={}\";$PATH\"\n", sq(&format!("{};{}", show(&root.join("bin")), show(&perl))));
    if !root.join("bin").join("libtoolize.exe").is_file() {
        b.say(&format!("{why}; building GNU's autoconf, automake and libtool once, into {}", show(&root)));
        let _ = std::fs::remove_dir_all(&root);
        let (outer, vars) = (b.work.clone(), b.setup.clone());
        let r = AUTOTOOLS.iter().try_for_each(|(name, sha256, install)| {
            b.work = build_root().join(name);
            b.setup = format!("{vars}\n{setup}");
            std::fs::create_dir_all(&b.work).map_err(|e| format!("{}: {e}", show(&b.work)))?;
            let url = format!("https://ftpmirror.gnu.org/{}/{name}.tar.xz", name.split('-').next().unwrap_or(name));
            let (src, _) = fetch(b, &Spec::Archive { url, sha256: sha256.to_string() })?;
            b.run(&format!("cd {} && ./configure --prefix={} && {install}", sq(&show(&src)), sq(&show(&root)))).map_err(|_| format!("{name}, which it needs, doesn't build: see {}", show(&b.log())))?;
            launchers(&root)?;
            let _ = std::fs::remove_dir_all(&b.work);
            Ok::<(), String>(())
        });
        (b.work, b.setup) = (outer, vars);
        if r.is_err() {
            let _ = std::fs::remove_dir_all(&root);
        }
        r?;
    }
    if configure_ac.contains("AM_GNU_GETTEXT") {
        // autopoint, which has its files in a git repository.
        b.tool("git")?;
        let bin = tool(b.ctx, "gettext-tools", "autopoint")?;
        let macros = bin.with_file_name("share").join("aclocal");
        setup.push_str(&format!("export PATH=\"$PATH;\"{} ACLOCAL_PATH={}\"${{ACLOCAL_PATH:+;$ACLOCAL_PATH}}\"\n", sq(&show(&bin)), sq(&show(&macros))));
    }
    Ok(setup)
}

/// The same for a project that asks for them, with the Perl it has.
fn own_autotools(b: &mut Build) -> Result<(), String> {
    autotools(b, "", "this project wants GNU's autotools")?;
    let from = crate::conda::cache_root().join("tools").join("autotools");
    let perl = show(&tool(b.ctx, "perl", "perl")?.join("perl"));
    let _ = std::fs::remove_dir_all(b.inst());
    for f in walk(&from).iter().filter(|f| ext(f, ".exe").is_none()) {
        let to = b.inst().join(f);
        let io = |e: std::io::Error| format!("{}: {e}", show(&to));
        std::fs::create_dir_all(to.parent().unwrap()).map_err(io)?;
        let data = std::fs::read(from.join(f)).map_err(io)?;
        let data = match String::from_utf8(data) {
            Ok(t) => t.replace(&show(&from), &show(&b.inst())).replace(&format!("#! {perl}"), "#! /usr/bin/env perl").replace(&format!("#!{perl}"), "#!/usr/bin/env perl").replace(&perl, "perl").into_bytes(),
            Err(e) => e.into_bytes(),
        };
        std::fs::write(&to, data).map_err(io)?;
    }
    Ok(())
}

/// Windows' programs (Perl, CMake) can't start a script. For each in `bin`
/// a `NAME.exe` beside it, which is qpsh and runs it. Returns the new files.
fn launchers(root: &Path) -> Result<Vec<String>, String> {
    let qpsh = std::env::current_exe().map_err(|e| e.to_string())?;
    let bin = root.join("bin");
    let mut made: Vec<String> = Vec::new();
    for f in walk(&bin) {
        let (script, exe) = (bin.join(&f), bin.join(format!("{f}.exe")));
        if ext(&f, ".exe").is_some() || exe.exists() || !std::fs::File::open(&script).is_ok_and(|mut h| { let mut b = [0u8; 2]; h.read_exact(&mut b).is_ok() && b == *b"#!" }) {
            continue;
        }
        // A copy only on another drive than qpsh's, and one for all.
        let first = made.first().map(|m| root.join(m));
        let link = std::fs::hard_link(&qpsh, &exe).or_else(|_| first.map_or(Err(std::io::ErrorKind::NotFound.into()), |m| std::fs::hard_link(m, &exe)));
        link.or_else(|_| std::fs::copy(&qpsh, &exe).map(|_| ())).map_err(|e| format!("{}: {e}", show(&exe)))?;
        made.push(format!("bin/{f}.exe"));
    }
    Ok(made)
}

/// Where a library is built. Short, since compilers and CMake still stop at
/// 260 characters.
fn work_dir(p: &Project, family: Family, name: &str) -> PathBuf {
    let id = format!("{} {name}", show(&p.source_dir(family)).to_lowercase());
    build_root().join(&net::hex(&net::sha256(id.as_bytes()))[..8])
}

fn start<'a, 'b>(ctx: &'a mut qcore::Ctx<'b>, p: &Project, family: Family, name: &str) -> Result<Build<'a, 'b>, String> {
    let work = work_dir(p, family, name);
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", show(&work)))?;
    let env = project::with_env_bin(p, ctx.env.to_vec());
    let get = |k: &str| env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    // The compiler the user chose, if it is one of the family.
    let chosen = get("CC").filter(|cc| toolchain::of_compiler(cc, &env) == Some(family));
    let mut path = Vec::new();
    let (cc, cxx) = match toolchain::builder(family, &env) {
        Some(mut gcc) => {
            if family == Family::Zig {
                gcc = toolchain::zig_as_gcc(&gcc).map_err(|e| format!("could not set zig up: {e}"))?;
                path.extend(gcc.parent().map(|d| d.to_path_buf()));
            }
            let cc = show(&gcc);
            let cxx = cc.strip_suffix("gcc.exe").map_or(cc.clone(), |s| format!("{s}g++.exe"));
            (cc, cxx)
        }
        None if family.mingw() => return Err(format!("{} isn't on PATH, and it has to build {name}{}", family.compiler(), if family == Family::Gnu { ": `organic add gcc gxx` installs one" } else { "" })),
        // (Also for clang and icx, which link what cl made: most projects mean cl's
        // options when they say Windows.)
        None if toolchain::have_msvc() => ("cl".into(), "cl".into()),
        None => match chosen {
            Some(cc) => (cc.clone(), get("CXX").unwrap_or(cc)),
            None => ("clang".into(), "clang++".into()),
        },
    };
    // The project's other libraries, also outside of its folder.
    crate::invalidate();
    let mut prefixes: Vec<String> = crate::detect(&p.root, &env).iter().map(|x| show(&x.root)).collect();
    prefixes.dedup();
    let setup = format!("unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS LIBS DESTDIR MAKEFLAGS\nexport QPSH_AUTO_PERL=1 {}={} ORGANIC_PREFIX={} CC={} CXX={}\ncommand -v \"${{CC%% *}}\" >/dev/null || {{ echo \"$CC: not found\"; exit 1; }}", toolchain::VAR, family.name(), sq(&prefixes.join(";")), sq(&cc), sq(&cxx));
    let (env, others) = without_other_gccs(env);
    let drop: String = others.iter().map(|d| format!("PATH=\";$PATH;\"; PATH=${{PATH//\";\"{0}\";\"/;}}; PATH=${{PATH#;}}; PATH=${{PATH%;}}\n", sq(d))).collect();
    let setup = drop + &setup;
    Ok(Build { ctx, family, work, setup, path, env, unix: false, elsewhere: false, keep_log: false, license: String::new() })
}

/// `env` without the folders in PATH that have a gcc after the first one; those, as they
/// are written there.
fn without_other_gccs(env: Vec<(String, String)>) -> (Vec<(String, String)>, Vec<String>) {
    let Some(i) = env.iter().rposition(|(k, _)| k.eq_ignore_ascii_case("PATH")) else { return (env, Vec::new()) };
    let mut env = env;
    let first = toolchain::find_program(&env, "gcc").and_then(|g| g.parent().map(show));
    let (mut kept, mut others) = (Vec::new(), Vec::new());
    for d in env[i].1.split(';') {
        let other = qcore::is_file(&Path::new(d).join("gcc.exe")) && !first.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(show(Path::new(d)).trim_end_matches('/')));
        if other { &mut others } else { &mut kept }.push(d.to_string());
    }
    env[i].1 = kept.join(";");
    (env, others)
}

/// Get the source into `s` of the work folder, once. Returns its folder and
/// the spec with the hash or commit it has.
fn fetch(b: &mut Build, spec: &Spec) -> Result<(PathBuf, Spec), String> {
    let s = b.work.join("s");
    let mark = b.work.join("source.txt");
    let top = |s: &Path| {
        let all: Vec<_> = std::fs::read_dir(s).into_iter().flatten().flatten().collect();
        match &all[..] {
            [one] if one.path().is_dir() => one.path(),
            _ => s.to_path_buf(),
        }
    };
    if let Some(done) = std::fs::read_to_string(&mark).ok().and_then(|t| Spec::parse(&t).ok()) {
        let plain = |s: &Spec| s.text().split('#').next().unwrap_or("").to_string();
        if s.is_dir() && (done == *spec || plain(spec) == spec.text() && plain(&done) == plain(spec)) {
            return Ok((top(&s), done));
        }
    }
    let _ = std::fs::remove_file(&mark);
    let _ = std::fs::remove_dir_all(&s);
    std::fs::create_dir_all(&s).map_err(|e| format!("{}: {e}", show(&s)))?;
    let done = match spec {
        Spec::Conan(_) | Spec::Autotools => return Err("not a source".into()),
        Spec::Archive { url, sha256 } => {
            let data = net::fetch(url)?;
            let sum = net::hex(&net::sha256(&data));
            if !sha256.is_empty() && sum != *sha256 {
                return Err(format!("{url}: not the file it should be (SHA-256 {sum}, expected {sha256})"));
            }
            if data.starts_with(b"PK\x03\x04") {
                for (name, member) in crate::archive::zip_entries(&data)? {
                    let safe = Path::new(&name).components().all(|c| matches!(c, std::path::Component::Normal(_)));
                    if !safe || name.contains(':') || name.ends_with('/') {
                        continue;
                    }
                    let f = s.join(&name);
                    std::fs::create_dir_all(f.parent().unwrap_or(&s)).and_then(|_| std::fs::write(&f, &member)).map_err(|e| format!("{}: {e}", show(&f)))?;
                }
            } else {
                let file = b.work.join("source.tar");
                std::fs::write(&file, &data).map_err(|e| format!("{}: {e}", show(&file)))?;
                let r = b.run("tar -xf source.tar -C s");
                let _ = std::fs::remove_file(&file);
                r.map_err(|_| format!("{url}: not an archive tar can unpack"))?;
            }
            // The archives that GitHub and GitLab make lack the submodules.
            if lacks_submodules(&top(&s)) {
                if let Some(git) = repository(url) {
                    b.say(&format!("that archive lacks the project's git submodules; getting {}", git.text()));
                    return fetch(b, &git);
                }
            }
            Spec::Archive { url: url.clone(), sha256: sum }
        }
        Spec::Git { url, tag, commit } => {
            b.tool("git")?;
            let (tag, commit) = if commit.is_empty() { newest(b.ctx, url, tag)? } else { (tag.clone(), commit.clone()) };
            // The commit alone, else (a server that refuses this) everything.
            b.run(&format!("cd s && export GIT_TERMINAL_PROMPT=0 && git init -q && git config core.autocrlf false && git config core.longpaths true && git remote add origin {u} && {{ git fetch -q --depth 1 origin {commit} || git fetch -q --tags origin; }} && git -c advice.detachedHead=false checkout -q {commit} && git submodule update -q --init --recursive --depth 1", u = sq(url))).map_err(|e| format!("{url}: git: {e}; see {}", show(&b.log())))?;
            Spec::Git { url: url.clone(), tag, commit }
        }
    };
    std::fs::write(&mark, done.text()).map_err(|e| format!("{}: {e}", show(&mark)))?;
    Ok((top(&s), done))
}

/// Does this source name submodules that aren't there? Those for tests and
/// examples aren't missed.
fn lacks_submodules(src: &Path) -> bool {
    let t = std::fs::read_to_string(src.join(".gitmodules")).unwrap_or_default();
    t.lines().filter_map(|l| l.trim().strip_prefix("path")?.trim_start().strip_prefix('=')).map(str::trim).any(|p| {
        let spare = p.split('/').any(|c| extra(c) || c.contains("gtest") || c.contains("googletest"));
        !spare && std::fs::read_dir(src.join(p)).map_or(true, |mut d| d.next().is_none())
    })
}

/// The repository and tag that an archive's address is of.
fn repository(url: &str) -> Option<Spec> {
    let git = |repo: &str, tag: &str| (!tag.is_empty()).then(|| Spec::Git { url: format!("{repo}.git"), tag: tag.to_string(), commit: String::new() });
    if let Some((repo, rest)) = url.split_once("/-/archive/") {
        return git(repo, rest.split('/').next()?);
    }
    let (repo, rest) = url.split_once("/archive/").filter(|(r, _)| r.starts_with("https://github.com/"))?;
    let tag = rest.strip_prefix("refs/tags/").unwrap_or(rest);
    git(repo, [".tar.gz", ".zip", ".tar.bz2", ".tar.xz"].iter().find_map(|e| tag.strip_suffix(e))?)
}

/// The tag (the newest release when it is empty, else the main branch) and
/// its commit.
fn newest(ctx: &mut qcore::Ctx, url: &str, tag: &str) -> Result<(String, String), String> {
    let git = match toolchain::find_program(ctx.env, "git") {
        Some(g) => g,
        None => tool(ctx, "git", "git")?.join("git.exe"),
    };
    let mut out = String::new();
    let mut r = ctx.host.popen_read(&format!("GIT_TERMINAL_PROMPT=0 {} ls-remote {} HEAD 'refs/tags/*' 'refs/heads/*' 2>/dev/null </dev/null", sq(&show(&git)), sq(url))).map_err(|e| e.to_string())?;
    let _ = r.read_to_string(&mut out);
    r.wait();
    newest_of(&out, tag).ok_or_else(|| if tag.is_empty() { format!("{url}: no git repository there") } else { format!("{url}: no tag or branch {tag}") })
}

fn newest_of(refs: &str, tag: &str) -> Option<(String, String)> {
    let mut all: HashMap<&str, &str> = HashMap::new();
    for l in refs.lines() {
        let (commit, name) = l.split_once('\t')?;
        // The commit of an annotated tag comes after it.
        all.insert(name.trim_end_matches("^{}"), commit);
    }
    let of = |n: &str| all.get(n).map(|c| c.to_string());
    if !tag.is_empty() {
        return of(&format!("refs/tags/{tag}")).or_else(|| of(&format!("refs/heads/{tag}"))).map(|c| (tag.to_string(), c));
    }
    // v1.2.3, 1.2, release-1.2, name-1.2.3; not v2.0-rc1.
    let version = |t: &str| {
        let at = t.find(|c: char| c.is_ascii_digit())?;
        let (word, v) = t.split_at(at);
        let test = |w: &str| ["rc", "beta", "alpha", "pre", "dev", "test", "nightly"].iter().any(|x| w.to_ascii_lowercase().contains(x));
        let fine = v.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')) && v.contains(['.', '_']) && !test(word);
        fine.then(|| crate::conda::Version::parse(&v.replace(['_', '-'], ".")))
    };
    let best = all.keys().filter_map(|n| n.strip_prefix("refs/tags/")).filter_map(|t| Some((version(t)?, t))).max_by(|a, b| a.0.cmp(&b.0).then(b.1.len().cmp(&a.1.len())));
    match best {
        Some((_, t)) => Some((t.to_string(), of(&format!("refs/tags/{t}"))?)),
        None => Some((String::new(), of("HEAD")?)),
    }
}

/// How a source is built, in the order to try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Cmake,
    Meson,
    Configure,
    /// configure.ac, but no configure yet.
    Autoconf,
    Make,
}

fn ways(src: &Path) -> Vec<(How, PathBuf)> {
    let files = [(How::Cmake, "CMakeLists.txt"), (How::Meson, "meson.build"), (How::Configure, "configure")];
    let mut out = Vec::new();
    // A folder's CMakeLists.txt or meson.build may be a part of the one above.
    let whole = |f: &Path| f.file_name().is_some_and(|n| n == "configure") || std::fs::read(f).is_ok_and(|t| String::from_utf8_lossy(&t).to_ascii_lowercase().split("project").skip(1).any(|r| r.trim_start().starts_with('(')));
    out.extend(files.iter().filter(|(_, f)| src.join(f).is_file()).map(|(h, _)| (*h, src.to_path_buf())));
    if !src.join("configure").is_file() && ["configure.ac", "configure.in"].iter().any(|f| src.join(f).is_file()) {
        out.push((How::Autoconf, src.to_path_buf()));
    }
    let mut at = |d: &Path| out.extend(files.iter().filter(|(_, f)| d.join(f).is_file() && whole(&d.join(f))).map(|(h, _)| (*h, d.to_path_buf())));
    // zstd, lz4: build/cmake; davs2: build/linux.
    for d in ["build/cmake", "cmake", "build", "build/generic", "build/linux", "source", "src", "contrib/cmake"] {
        at(&src.join(d));
    }
    if ["Makefile", "makefile", "GNUmakefile"].iter().any(|f| src.join(f).is_file()) {
        out.push((How::Make, src.to_path_buf()));
    }
    out
}

/// Switches for tests, examples and documentation, which only take time.
fn extra(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.split(['_', '-']).any(|w| matches!(w.trim_end_matches('S'), "TEST" | "TESTING" | "UNITTEST" | "EXAMPLE" | "SAMPLE" | "DEMO" | "BENCH" | "BENCHMARK" | "FUZZ" | "FUZZER" | "FUZZING" | "DOC" | "MANPAGE" | "MAN"))
}

fn build_script(how: How, dir: &Path, b: &mut Build) -> Result<String, String> {
    let (src, inst) = (sq(&show(dir)), show(&b.inst()));
    let jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
    // Configure scripts and makefiles are written for gcc's options: for
    // MSVC's libraries clang, which has the same, where it is installed.
    let gcc_like = if b.family == Family::Msvc { "if command -v clang >/dev/null 2>&1; then export CC=clang CXX=clang++ AR=llvm-ar RANLIB=llvm-ranlib NM=llvm-nm; fi\n" } else { "" };
    Ok(match how {
        How::Cmake => {
            b.tool("cmake")?;
            b.tool("ninja")?;
            let file = dir.join("CMakeLists.txt");
            let text = std::fs::read(&file).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            if !text.to_ascii_lowercase().contains("cmake_minimum_required") {
                // CMake 4 insists on it.
                let _ = std::fs::write(&file, format!("cmake_minimum_required(VERSION 3.10)\n{text}"));
            }
            let mut opts = String::new();
            for o in crate::scan::cmake_options(&text) {
                let n = o.to_ascii_uppercase();
                let value = if extra(&o) {
                    "OFF"
                } else if ["RUNTIME", "CRT", "MSVCRT"].iter().any(|r| n.contains(r)) || n == "BUILD_SHARED_LIBS" {
                    continue;
                } else if n.contains("SHARED") {
                    "OFF"
                } else if n.contains("BUILD_STATIC") || n.contains("ENABLE_STATIC") {
                    "ON"
                } else {
                    continue;
                };
                opts.push_str(&format!(" -D{}={value}", sq(&o)));
            }
            format!("cmake -S {src} -B b -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX={} -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL{opts} && cmake --build b && cmake --install b", sq(&inst))
        }
        How::Meson => {
            b.tool("ninja")?;
            let meson = if toolchain::find_program(&b.env, "meson").is_some() { "meson".to_string() } else { format!("env {} meson", b.uv()?) };
            let text = ["meson.options", "meson_options.txt"].iter().find_map(|f| std::fs::read_to_string(dir.join(f)).ok()).unwrap_or_default();
            let opts: String = crate::scan::meson_options(&text).iter().filter(|(n, _)| extra(n)).filter_map(|(n, kind)| match kind.as_str() {
                "boolean" => Some(format!(" -D{n}=false")),
                "feature" => Some(format!(" -D{n}=disabled")),
                _ => None,
            }).collect();
            format!("{meson} setup b {src} --prefix {} --libdir lib --buildtype release --default-library static -Db_vscrt=md{opts} && {meson} compile -C b && {meson} install -C b", sq(&inst))
        }
        How::Configure | How::Autoconf => {
            let mut before = String::new();
            if how == How::Autoconf {
                let ac = ["configure.ac", "configure.in"].iter().find_map(|f| std::fs::read(dir.join(f)).ok()).unwrap_or_default();
                let ac = String::from_utf8_lossy(&ac);
                before = autotools(b, &ac, "this source has no configure script")?;
                // aclocal wants the folder the project names.
                let macros = ac.split("AC_CONFIG_MACRO_DIR").nth(1).and_then(|r| r.split_once('[')?.1.split_once(']')).map(|(d, _)| format!("mkdir -p {}\n", sq(d))).unwrap_or_default();
                before = format!("{before}cd {src} || exit\n{macros}autoreconf -fi || exit\n");
            }
            let generated = how == How::Autoconf || std::fs::read(dir.join("configure")).is_ok_and(|t| String::from_utf8_lossy(&t).contains("Autoconf"));
            let opts = if generated { " --host=x86_64-w64-mingw32 --disable-dependency-tracking" } else { "" };
            // In the source folder, as people do: some can't do it elsewhere.
            format!("{before}{gcc_like}cd {src} && {{ [ ! -f config.status ] || make distclean; }}; {{ sh ./configure --prefix={i} --disable-shared --enable-static{opts} || sh ./configure --prefix={i}; }} && make -j{jobs} && make install", i = sq(&inst))
        }
        How::Make => format!("{gcc_like}cd {src} && make -j{jobs} CC=\"$CC\" CXX=\"$CXX\" PREFIX={i} prefix={i} && make install PREFIX={i} prefix={i}", i = sq(&inst)),
    })
}

/// gcc 15 compiles C23 when nothing is said, where `bool` is a keyword and
/// `f()` has no parameters.
fn needs_older_c(log: &str) -> bool {
    ["'bool' cannot be defined via 'typedef'", "cannot use keyword 'bool'", "cannot use keyword 'true'", "cannot use keyword 'false'", "error: too many arguments to function", "is a keyword with '-std=c23' onwards"].iter().any(|m| log.contains(m))
}

/// Build a source into the `i` of the work folder.
fn compile(b: &mut Build, src: &Path, name: &str, version: &str) -> Result<(), String> {
    // Building changes the source: another try gets it anew.
    let _ = std::fs::remove_file(b.work.join("source.txt"));
    if walk(src).iter().any(|f| ext(f, ".asm").is_some()) {
        b.tool("nasm")?;
    }
    let ways = ways(src);
    if ways.is_empty() {
        return Err("it has no CMakeLists.txt, meson.build, configure or Makefile".into());
    }
    b.unix = ways.iter().all(|(how, _)| !matches!(how, How::Cmake | How::Meson));
    if b.unix && b.elsewhere && b.family == Family::Msvc {
        return Err("its own build files are for Unix".into());
    }
    let mut last = String::new();
    // What cl can't compile (C11's atomics, arrays of a variable length)
    // clang-cl often can, for the same libraries.
    let clang_cl = b.family == Family::Msvc && b.setup.contains("CC='cl'") && toolchain::find_llvm(b.ctx.env, "clang-cl").is_some();
    for ((how, dir), again) in ways.iter().flat_map(|w| [(w, false), (w, true)]) {
        let clang = clang_cl && matches!(how, How::Cmake | How::Meson);
        let old_c = b.family.mingw() && again && std::fs::read(b.log()).is_ok_and(|t| needs_older_c(&String::from_utf8_lossy(&t)));
        if again && !clang && !old_c {
            continue;
        }
        for d in ["b", "i"] {
            let _ = std::fs::remove_dir_all(b.work.join(d));
        }
        let mut script = build_script(*how, dir, b)?;
        if old_c {
            b.say(&format!("{name} is written in older C than this compiler takes; trying -std=gnu17"));
            script = format!("export CC=\"$CC -std=gnu17\"\n{script}");
        } else if again {
            b.say(&format!("{name} doesn't build with cl; trying clang-cl"));
            script = format!("export CC=clang-cl CXX=clang-cl\n{script}");
        }
        last = match b.run(&script) {
            Ok(()) => {
                collect(b, dir)?;
                let made = walk(&b.inst());
                if made.iter().any(|f| useful(f)) {
                    if made.iter().any(|f| is_lib(f)) && !made.iter().any(|f| f.starts_with("include/")) {
                        b.say(&format!("WARNING: {name}'s build installs no headers, and organic didn't find any"));
                    }
                    return finish(b, name, version);
                }
                "it built, but there is no library or program in it".into()
            }
            Err(e) if qcore::interrupted() => return Err(e),
            Err(_) => {
                if library_alone(b, *how, dir, name)? {
                    b.say(&format!("a part of {name} doesn't build, but its library does (log: {})", show(&b.log())));
                    b.keep_log = true;
                    return finish(b, name, version);
                }
                "it doesn't build".into()
            }
        };
    }
    Err(last)
}

/// After a build that failed: make all that can be made and install that. Is
/// the library among it, and only a program of the project isn't?
fn library_alone(b: &mut Build, how: How, src: &Path, name: &str) -> Result<bool, String> {
    let make = !matches!(how, How::Cmake | How::Meson);
    let configured = match how {
        How::Cmake | How::Meson => b.work.join("b").join("build.ninja").is_file(),
        How::Configure | How::Autoconf => src.join("Makefile").is_file(),
        How::Make => true,
    };
    if !configured {
        return Ok(false);
    }
    // CMake stops installing at the first file that is missing; each folder
    // has a script of its own.
    let i = sq(&show(&b.inst()));
    let dirs = if how == How::Make { format!("PREFIX={i} prefix={i} CC=\"$CC\" CXX=\"$CXX\"") } else { String::new() };
    let script = if make { format!("cd {} && {{ make -k {dirs}; make -k install {dirs}; }}\n:", sq(&show(src))) } else { format!("ninja -C b -k 0\nfind b -name cmake_install.cmake | while read -r f; do cmake -DCMAKE_INSTALL_LOCAL_ONLY=1 -DCMAKE_INSTALL_PREFIX={i} -P \"$f\"; done\n:") };
    b.run(&script)?;
    let want = crate::sources::norm(name);
    let made = |b: &Build| walk(&b.inst()).iter().any(|f| is_lib(f) && crate::sources::norm(f.rsplit('/').next().unwrap_or(f)).contains(&want));
    if !made(b) {
        let _ = std::fs::remove_dir_all(b.inst());
        collect(b, src)?;
    }
    Ok(made(b) && walk(&b.inst()).iter().any(|f| f.starts_with("include/")))
}

/// For a project whose build installs nothing, or no headers: its libraries
/// and headers.
fn collect(b: &Build, src: &Path) -> Result<(), String> {
    let inst = b.inst();
    let there = walk(&inst);
    if there.iter().any(|f| f.starts_with("include/")) || there.iter().any(|f| useful(f)) && !there.iter().any(|f| is_lib(f)) {
        return Ok(());
    }
    let copy = |from: PathBuf, to: PathBuf| std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::copy(&from, &to)).map(|_| ()).map_err(|e| format!("{}: {e}", show(&from)));
    let build = if b.work.join("b").is_dir() { b.work.join("b") } else { src.to_path_buf() };
    let base = |f: &str| f.rsplit('/').next().unwrap_or(f).to_string();
    // Some install the library and forget its headers.
    let mut any = there.iter().any(|f| is_lib(f));
    for f in walk(&build).into_iter().filter(|_| there.is_empty()) {
        if is_lib(&f) {
            copy(build.join(&f), inst.join("lib").join(base(&f)))?;
            any = true;
        } else if ext(&f, ".dll").is_some() {
            copy(build.join(&f), inst.join("bin").join(base(&f)))?;
        }
    }
    let header = |f: &String| [".h", ".hpp", ".hh", ".hxx", ".inl"].iter().any(|e| ext(f, e).is_some());
    if let Some(include) = ["include", "inc"].iter().map(|d| src.join(d)).find(|d| d.is_dir()) {
        for f in walk(&include).iter().filter(|f| header(f)) {
            copy(include.join(f), inst.join("include").join(f))?;
        }
    } else if any {
        // Beside the sources: in the top folder, or the one that has them.
        let all = walk(src);
        let dir = ["", "src/", "source/", "lib/"].iter().find(|d| all.iter().any(|f| header(f) && f.strip_prefix(**d).is_some_and(|r| !r.contains('/'))));
        for (f, r) in dir.iter().flat_map(|d| all.iter().filter_map(|f| Some((f, f.strip_prefix(**d)?)))).filter(|(f, r)| header(f) && !r.contains('/')) {
            copy(src.join(f), inst.join("include").join(r))?;
        }
    }
    Ok(())
}

const BUILTINS: &str = "clang_rt.builtins-x86_64";

/// Does this library use one of clang's own functions?
fn needs_builtins(lib: &[u8]) -> bool {
    let names = [&b"__cpu_model"[..], b"__cpu_indicator_init", b"__udivti3", b"__umodti3", b"__divti3", b"__modti3"];
    (0..lib.len()).filter(|&i| lib[i..].starts_with(b"__")).any(|i| names.iter().any(|n| lib[i..].starts_with(n)))
}

/// What an install needs to be of use from pkg-config and MSVC.
/// A library's CMake file whose options for the programs that use it are cl's
/// (`INTERFACE_COMPILE_OPTIONS "/EHsc"`): clang takes those for files, so they
/// are left out for compilers with gcc's options.
fn for_clang(t: &str) -> Option<String> {
    const KEY: &str = "INTERFACE_COMPILE_OPTIONS \"";
    let mut changed = false;
    let mut out = String::with_capacity(t.len() + 400);
    for l in t.split_inclusive('\n') {
        let Some((i, end)) = l.find(KEY).map(|i| i + KEY.len()).and_then(|i| Some((i, i + l[i..].find('"')?))) else {
            out.push_str(l);
            continue;
        };
        let options: Vec<String> = l[i..end].split(';').map(|o| if o.starts_with('/') { format!("$<$<NOT:${{organic_gnu}}>:{o}>") } else { o.to_string() }).collect();
        let options = options.join(";");
        changed |= options != l[i..end];
        out.push_str(&format!("{}{options}{}", &l[..i], &l[end..]));
    }
    let head = "set(organic_gnu 0)\nif(CMAKE_CXX_COMPILER_FRONTEND_VARIANT STREQUAL \"GNU\" OR CMAKE_C_COMPILER_FRONTEND_VARIANT STREQUAL \"GNU\")\n  set(organic_gnu 1)\nendif()\n";
    changed.then(|| format!("{head}{out}"))
}

/// Does this archive use the C++ library of gcc or clang?
fn needs_cxx(data: &[u8]) -> bool {
    [&b"__gxx_personality_"[..], b"_ZSt", b"_ZNSt", b"_ZNKSt"].iter().any(|n| data.windows(n.len()).any(|w| w == *n))
}

fn finish(b: &Build, name: &str, version: &str) -> Result<(), String> {
    let inst = b.inst();
    let io = |p: &Path, e: std::io::Error| format!("{}: {e}", show(p));
    let mut files = walk(&inst);
    if b.family == Family::Msvc {
        // Meson and configure name them as gcc does.
        for f in files.iter_mut() {
            let Some(stem) = ext(f, ".a").filter(|s| ext(s, ".dll").is_none()) else { continue };
            let lib = format!("{stem}.lib");
            if !inst.join(&lib).exists() {
                std::fs::rename(inst.join(&*f), inst.join(&lib)).map_err(|e| io(&inst.join(&lib), e))?;
                *f = lib;
            }
        }
    }
    // What clang made may need its own functions, which cl's users lack.
    let mut builtins = "";
    if b.family == Family::Msvc && files.iter().filter(|f| ext(f, ".lib").is_some()).any(|f| std::fs::read(inst.join(f)).is_ok_and(|d| needs_builtins(&d))) {
        let lib = toolchain::find_llvm(b.ctx.env, "clang").and_then(|c| std::fs::read_dir(c.parent()?.parent()?.join("lib").join("clang")).ok()?.flatten().map(|e| e.path().join("lib").join("windows").join(format!("{BUILTINS}.lib"))).find(|f| f.is_file()));
        if let Some(lib) = lib {
            let to = inst.join("lib").join(format!("{BUILTINS}.lib"));
            std::fs::copy(&lib, &to).map_err(|e| io(&to, e))?;
            builtins = BUILTINS;
        }
    }
    // Where the linker looks: some put it in a folder of its own.
    let find = |n: &str| files.iter().filter(|f| is_lib(f)).find(|f| lib_name(f, b.family) == n).cloned();
    // One header for both, that takes the library for a DLL.
    let dll = |f: &String| f.ends_with(".dll.a") || std::fs::read(inst.join(f)).is_ok_and(|d| d.windows(20).any(|w| w == b"__IMPORT_DESCRIPTOR_"));
    if !files.iter().filter(|f| is_lib(f)).any(dll) {
        for f in files.iter().filter(|f| f.starts_with("include/")) {
            let p = inst.join(f);
            let Ok(t) = std::fs::read_to_string(&p) else { continue };
            let new = t.replace("__declspec(dllimport)", "").replace("__declspec( dllimport )", "").replace("__attribute__((dllimport))", "");
            if new != t {
                std::fs::write(&p, new).map_err(|e| io(&p, e))?;
            }
        }
    }
    if b.family == Family::Msvc {
        for f in files.iter().filter(|f| ext(f, ".cmake").is_some()) {
            let p = inst.join(f);
            if let Some(new) = std::fs::read_to_string(&p).ok().and_then(|t| for_clang(&t)) {
                std::fs::write(&p, new).map_err(|e| io(&p, e))?;
            }
        }
    }
    let pcs: Vec<&String> = files.iter().filter(|f| ext(f, ".pc").is_some()).collect();
    let dir = inst.join("lib").join("pkgconfig");
    std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    for f in &pcs {
        let from = inst.join(f);
        let t = std::fs::read_to_string(&from).map_err(|e| io(&from, e))?;
        let named: Vec<(String, Option<String>)> = libraries(&t).into_iter().map(|n| (n.clone(), find(&n))).collect();
        for (n, f) in named.iter().filter_map(|(n, f)| Some((n, f.as_ref()?))) {
            let to = inst.join("lib").join(if b.family == Family::Msvc { format!("{n}.lib") } else { f.rsplit('/').next().unwrap_or(f).to_string() });
            if !to.exists() {
                std::fs::copy(inst.join(f), &to).map_err(|e| io(&to, e))?;
            }
        }
        let all_shared = named.iter().filter_map(|(_, f)| f.as_ref()).all(dll) && named.iter().any(|(_, f)| f.is_some());
        let mut t = if all_shared { t } else { static_pc(&t) };
        if b.family == Family::Msvc {
            t = without_unix_libraries(&t, &|n| find(n).is_some());
        }
        // A C program can't know that the archive has C++ in it.
        let cxx = if b.family == Family::Gnu { "stdc++" } else { "c++" };
        let has_cxx = |f: &String| std::fs::read(inst.join(f)).is_ok_and(|d| needs_cxx(&d));
        if b.family.mingw() && !all_shared && !t.contains("-lstdc++") && !t.contains("-lc++") && named.iter().filter_map(|(_, f)| f.as_ref()).any(has_cxx) {
            t = t.lines().map(|l| if l.starts_with("Libs:") { format!("{l} -l{cxx}\n") } else { format!("{l}\n") }).collect();
        }
        if !builtins.is_empty() {
            t = t.lines().map(|l| if l.starts_with("Libs:") { format!("{l} -l{builtins}\n") } else { format!("{l}\n") }).collect();
        }
        std::fs::write(&from, t).map_err(|e| io(&from, e))?;
        // Some install it in libdata/pkgconfig.
        if !f.starts_with("lib/pkgconfig/") && !f.starts_with("share/pkgconfig/") {
            let to = dir.join(f.rsplit('/').next().unwrap_or(f));
            std::fs::rename(&from, &to).map_err(|e| io(&to, e))?;
        }
    }
    if pcs.is_empty() && files.iter().any(|f| is_lib(f) || f.starts_with("include/")) {
        let libs: String = files.iter().filter(|f| is_lib(f) && f.starts_with("lib/") && f.matches('/').count() == 1).map(|f| format!(" -l{}", if b.family == Family::Msvc { ext(f, ".lib").unwrap_or(f).trim_start_matches("lib/") } else { lib_name(f, b.family) })).collect();
        let libs = if builtins.is_empty() { libs } else { format!("{libs} -l{builtins}") };
        let t = format!("prefix=${{pcfiledir}}/../..\nincludedir=${{prefix}}/include\nlibdir=${{prefix}}/lib\n\nName: {name}\nDescription: {name}, built by organic\nVersion: {version}\nLibs: -L${{libdir}}{libs}\nCflags: -I${{includedir}}\n");
        let pc = dir.join(format!("{name}.pc"));
        std::fs::write(&pc, t).map_err(|e| io(&pc, e))?;
    }
    Ok(())
}

/// `lib/x/libfoo.lib` is what `-lfoo` asks for.
fn lib_name(f: &str, family: Family) -> &str {
    let f = f.rsplit('/').next().unwrap_or(f);
    let stem = [".dll.a", ".a", ".lib"].iter().find_map(|e| ext(f, e)).unwrap_or(f);
    match stem.strip_prefix("lib") {
        Some(s) if !s.is_empty() && (family == Family::Msvc || ext(f, ".a").is_some()) => s,
        _ => stem,
    }
}

/// The names in `-lfoo` of a .pc file.
fn libraries(pc: &str) -> Vec<String> {
    pc.lines().filter(|l| l.starts_with("Libs")).flat_map(|l| l.split_whitespace()).filter_map(|w| w.strip_prefix("-l")).map(|n| n.trim_matches('"').to_string()).collect()
}

/// MSVC has the functions of these in its C runtime, or not at all, and its
/// linker stops at a library that isn't there. `-openmp` is for cl: the
/// objects name OpenMP's library.
fn without_unix_libraries(pc: &str, have: &dyn Fn(&str) -> bool) -> String {
    let none = |w: &str| matches!(w, "-pthread" | "-openmp" | "/openmp") || w.strip_prefix("-l").is_some_and(|n| matches!(n, "m" | "c" | "dl" | "rt" | "pthread" | "util" | "atomic" | "stdc++" | "c++" | "gcc" | "gcc_s" | "gcc_eh" | "mingw32" | "mingwex" | "winpthread") && !have(n));
    pc.lines().map(|l| match l.strip_prefix("Libs") {
        Some(_) => l.split(' ').filter(|w| !none(w.trim())).collect::<Vec<_>>().join(" ") + "\n",
        None => format!("{l}\n"),
    }).collect()
}

/// A static library's .pc file names what it needs only for `--static`,
/// which no build asks for on Windows: name it for all.
fn static_pc(t: &str) -> String {
    let field = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_string()).unwrap_or_default();
    let mut out = String::new();
    for (public, private) in [("Libs:", "Libs.private:"), ("Requires:", "Requires.private:")] {
        let (a, b) = (field(public), field(private));
        let sep = if public == "Requires:" && !a.is_empty() && !b.is_empty() { ", " } else { " " };
        let all = format!("{a}{sep}{b}").trim().to_string();
        if !all.is_empty() {
            out.push_str(&format!("{public} {all}\n"));
        }
    }
    let rest: String = t.lines().filter(|l| !["Libs:", "Libs.private:", "Requires:", "Requires.private:"].iter().any(|k| l.starts_with(k))).map(|l| format!("{l}\n")).collect();
    rest + &out
}

/// ConanCenter's package and all it needs, by Conan itself: ready-made for
/// MSVC where it has that, else built by its recipe.
/// `Current cppstd (14) is lower than the required C++ standard (20).`
fn needed_std(log: &str) -> Option<String> {
    let rest = &log[log.rfind("lower than the required C++ standard (")? + "lower than the required C++ standard (".len()..];
    let std = rest.split(')').next()?;
    (std.len() == 2 && std.bytes().all(|c| c.is_ascii_digit())).then(|| std.to_string())
}

fn conan(b: &mut Build, reference: &str) -> Result<(), String> {
    if reference.is_empty() || !reference.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._+-#".contains(&c)) {
        return Err(format!("{reference}: not a Conan package"));
    }
    for d in ["b", "i"] {
        let _ = std::fs::remove_dir_all(b.work.join(d));
    }
    b.tool("ninja")?;
    b.tool("cmake")?;
    let uv = b.uv()?;
    let home = build_root().with_file_name("conan");
    let profile = format!("organic-{}", b.family.name());
    let compilers = if b.family.mingw() { " -c \"tools.build:compiler_executables={'c':'$CC','cpp':'$CXX'}\"" } else { "" };
    let install = format!("conan install --requires={} -of b -g PkgConfigDeps -g CMakeDeps --deployer=full_deploy -pr:a {profile} -s build_type=Release -c tools.cmake.cmaketoolchain:generator=Ninja{compilers}", sq(reference));
    let msvc = b.family == Family::Msvc;
    let script = |std: Option<&str>| {
        // A DLL first: it goes with every C runtime, a static library only with
        // programs that have theirs as a DLL too (FFmpeg hasn't).
        let ready = |shared: &str| format!("{install} -s compiler.version=194 -s compiler.cppstd={} {shared}--build=never || ", std.unwrap_or("17"));
        let ready = if msvc { ready("-o '*:shared=True' ") + &ready("") } else { String::new() };
        let std = std.map(|s| format!(" -s compiler.cppstd={s}")).unwrap_or_default();
        // (With CC=clang Conan would take clang's settings, for which nothing is ready-made.)
        let plain = if msvc { "unset CC CXX\n" } else { "" };
        format!("{plain}export CONAN_HOME={}\nconan() {{ env {uv} --from 'conan>=2,<3' conan \"$@\"; }}\nconan profile detect --force --name {profile} && {{ {ready}{install}{std} --build=missing; }} && {{ conan cache path {} > recipe.txt || :; }}", sq(&show(&home)), sq(reference))
    };
    if let Err(e) = b.run(&script(None)) {
        // It says which C++ it is for, if the usual one is too old.
        let log = std::fs::read_to_string(b.log()).unwrap_or_default();
        let std = needed_std(&log).ok_or(e)?;
        b.run(&script(Some(&std)))?;
    }
    let recipe = std::fs::read_to_string(b.work.join("recipe.txt")).unwrap_or_default();
    b.license = std::fs::read_to_string(Path::new(recipe.trim()).join("conanfile.py")).map(|t| license_of_recipe(&t.replace("\r\n", "\n"))).unwrap_or_default();
    let (out, inst) = (b.work.join("b"), b.inst());
    // Each package has a folder of its own: all of them into one.
    let deploy = out.join("full_deploy");
    let all = walk(&deploy);
    let roots: Vec<&str> = all.iter().filter_map(|f| f.strip_suffix("/conaninfo.txt")).collect();
    for r in &roots {
        for f in all.iter().filter_map(|f| f.strip_prefix(r)?.strip_prefix('/')).filter(|f| ["include/", "lib/", "bin/", "share/", "res/"].iter().any(|d| f.starts_with(d))) {
            let to = inst.join(f);
            std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::rename(deploy.join(r).join(f), &to)).map_err(|e| format!("{}: {e}", show(&to)))?;
        }
    }
    // The files Conan wrote for pkg-config and CMake name those folders.
    let base = show(&out);
    for f in walk(&out).iter().filter(|f| !f.contains('/')) {
        let (dir, prefix) = match f {
            f if f.ends_with(".pc") => ("lib/pkgconfig", "${pcfiledir}/../.."),
            f if f.ends_with(".cmake") && !f.starts_with("conan") => ("cmake", "${CMAKE_CURRENT_LIST_DIR}/.."),
            _ => continue,
        };
        let mut t = std::fs::read_to_string(out.join(f)).map_err(|e| format!("{f}: {e}"))?;
        for r in &roots {
            for from in [format!("{base}/full_deploy/{r}"), format!("${{CMAKE_CURRENT_LIST_DIR}}/full_deploy/{r}")] {
                t = t.replace(&from, prefix);
            }
        }
        let to = inst.join(dir).join(f);
        std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::write(&to, t)).map_err(|e| format!("{}: {e}", show(&to)))?;
    }
    if !walk(&inst).iter().any(|f| useful(f)) {
        return Err("Conan's package has no library or program in it".into());
    }
    finish(b, reference.split('/').next().unwrap_or(reference), "0")
}

/// Move what was built into the project, and list it.
fn install(b: &Build, root: &Path, name: &str, spec: &str, license: &str) -> Result<(), String> {
    let inst = b.inst();
    let (from, to) = (show(&inst), show(root));
    let old = [from.clone(), from.replace('/', "\\\\"), from.replace('/', "\\"), posix(&from)];
    let owned: Vec<String> = installed(root).iter().flat_map(|(n, _)| files_of(root, n)).collect();
    let mut files = walk(&inst);
    for f in &files {
        let (src, dst) = (inst.join(f), root.join(f));
        // Another library brought it already (Conan's zlib).
        if owned.contains(f) && dst.is_file() {
            continue;
        }
        // Scripts and settings name the folder they were installed to.
        let text = !is_lib(f) && [".dll", ".exe", ".pdb"].iter().all(|e| ext(f, e).is_none()) && std::fs::metadata(&src).is_ok_and(|m| m.len() < 4 << 20);
        let changed = text.then(|| std::fs::read_to_string(&src).ok()).flatten().filter(|t| old.iter().any(|o| t.contains(o.as_str())));
        let done = std::fs::create_dir_all(dst.parent().unwrap_or(root)).and_then(|_| match changed {
            Some(t) => std::fs::write(&dst, old.iter().fold(t, |t, o| t.replace(o.as_str(), &to))),
            None => std::fs::rename(&src, &dst).or_else(|_| std::fs::copy(&src, &dst).map(|_| ())),
        });
        done.map_err(|e| format!("{}: {e}", show(&dst)))?;
    }
    files.extend(launchers(root)?);
    let list = root.join(PACKAGES);
    std::fs::create_dir_all(&list).and_then(|_| std::fs::write(list.join(name), format!("{spec}\t{}\n{}\n", crate::value::plain_text(license).replace('\t', " "), files.join("\n")))).map_err(|e| format!("{}: {e}", show(&list)))
}

/// Libraries that a source asks for and that have to be there first, when
/// no index says it. Fetches the source; it stays for the build.
pub fn wants(ctx: &mut qcore::Ctx, p: &Project, name: &str, spec: &mut String) -> Result<crate::scan::Scan, String> {
    let family = toolchain::family_from(&p.root, &project::with_env_bin(p, ctx.env.to_vec())).0;
    let mut b = start(ctx, p, family, name)?;
    let (src, done) = fetch(&mut b, &Spec::parse(spec)?)?;
    *spec = done.text();
    Ok(crate::scan::scan(&src))
}

/// Remove a source that [`wants`] got and nobody will build.
pub fn forget(ctx: &qcore::Ctx, p: &Project, name: &str) {
    let family = toolchain::family_from(&p.root, &project::with_env_bin(p, ctx.env.to_vec())).0;
    let _ = std::fs::remove_dir_all(work_dir(p, family, name));
    let _ = std::fs::remove_dir(build_root());
}

/// The `[source]` libraries that [`sync`] would build.
pub fn todo(ctx: &qcore::Ctx, p: &Project, m: &Manifest) -> Vec<(String, String)> {
    let family = toolchain::family_from(&p.root, &project::with_env_bin(p, ctx.env.to_vec())).0;
    let there = installed(&p.source_dir(family));
    m.source.iter().filter(|e| !there.contains(e)).cloned().collect()
}

/// Make the prefix hold exactly the `[source]` libraries. `others` has more
/// places for a library, for when the first doesn't build. Returns those
/// that couldn't be built, and why.
/// `ports`: what vcpkg calls those that it could build too.
pub fn sync(ctx: &mut qcore::Ctx, p: &Project, m: &mut Manifest, others: &HashMap<String, Vec<Found>>, ports: &HashMap<String, String>) -> Result<Vec<(String, String)>, String> {
    if m.source.is_empty() {
        for dir in Family::ALL.iter().map(|f| p.source_dir(*f)).filter(|d| d.exists()) {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", show(&dir)))?;
        }
        return Ok(Vec::new());
    }
    let family = toolchain::family_from(&p.root, &project::with_env_bin(p, ctx.env.to_vec())).0;
    let root = p.source_dir(family);
    let there = installed(&root);
    for (n, spec) in &there {
        if !m.source.iter().any(|(k, v)| k == n && v == spec) {
            uninstall(&root, n);
        }
    }
    let todo: Vec<(String, String)> = m.source.iter().filter(|e| !there.contains(e)).cloned().collect();
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", show(&root)))?;
    if !p.global {
        let _ = std::fs::write(p.root.join(".organic").join(".gitignore"), "# organic's environment: rebuilt from organic.lock by `organic sync`\n*\n");
    }
    let _ = writeln!(ctx.stderr, "organic: building on this PC. Small libraries take seconds, big ones long. Ctrl-C stops it.");
    let mut failed = Vec::new();
    for (name, spec) in todo {
        let more = others.get(&name).cloned().unwrap_or_default();
        let mut specs = vec![spec.clone()];
        specs.extend(more.iter().map(|f| f.spec.clone()).filter(|s| *s != spec));
        let (mut why, mut unix) = (String::new(), false);
        for (i, spec) in specs.iter().enumerate() {
            let t0 = std::time::Instant::now();
            let mut b = start(ctx, p, family, &name)?;
            b.elsewhere = ports.contains_key(&name);
            if i > 0 {
                b.say(&format!("{name}: {why}; trying {spec}"));
            }
            if i == 0 {
                let _ = std::fs::remove_file(b.log());
            }
            let parsed = Spec::parse(spec)?;
            b.say(&format!("building {name} {} with {} ({})", parsed.version(), family.compiler(), spec.split('#').next().unwrap_or(spec)));
            let r = match &parsed {
                Spec::Conan(r) => conan(&mut b, r).map(|_| parsed.clone()),
                Spec::Autotools => own_autotools(&mut b).map(|_| parsed.clone()),
                _ => fetch(&mut b, &parsed).and_then(|(src, done)| {
                    b.license = std::fs::read_to_string(src.join("meson.build")).map(|t| license_of_meson(&t)).unwrap_or_default();
                    compile(&mut b, &src, &name, &parsed.version()).map(|_| done)
                }),
            };
            unix |= b.unix;
            // (A project's own word for its licence is often less exact than the lists'.)
            let license = |done: &Spec| match &parsed {
                Spec::Conan(_) | Spec::Autotools => b.license.clone(),
                _ => [more.iter().find(|f| f.spec == *spec).map(|f| f.license.clone()).unwrap_or_default(), crate::sources::license(&name, done, true), b.license.clone()].into_iter().find(|l| !l.is_empty()).unwrap_or_default(),
            };
            match r.and_then(|done| install(&b, &root, &name, &done.text(), &license(&done)).map(|_| done)) {
                Ok(done) => {
                    b.say(&format!("{name} is in {} ({:.0}s)", show(&root), t0.elapsed().as_secs_f64()));
                    if b.keep_log {
                        for d in std::fs::read_dir(&b.work).into_iter().flatten().flatten().filter(|d| d.path() != b.log()) {
                            let _ = std::fs::remove_dir_all(d.path());
                        }
                    } else {
                        let _ = std::fs::remove_dir_all(&b.work);
                    }
                    why.clear();
                    m.set_in(project::SOURCE, &name, &done.text());
                    break;
                }
                Err(e) if qcore::interrupted() => return Err(e),
                Err(e) => why = format!("{e} (log: {})", show(&b.log())),
            }
        }
        if !why.is_empty() {
            if family == Family::Msvc && unix {
                // (Without a gcc, CC=gcc means clang here.)
                let with = if toolchain::find_program(ctx.env, "gcc").is_some() { format!("CC=gcc organic add {name}") } else { format!("organic add gcc gxx {name}") };
                why.push_str(&format!("\norganic: {name} is written for Unix. If your project builds with gcc too, try `{with}`"));
            }
            failed.push((name, why));
        }
    }
    // Only if nothing else is being built.
    let _ = std::fs::remove_dir(build_root());
    if installed(&root).is_empty() {
        let _ = std::fs::remove_dir_all(&root);
    }
    crate::invalidate();
    Ok(failed)
}

/// The newest release of a library, for `organic update`.
pub fn update(ctx: &mut qcore::Ctx, name: &str, spec: &str) -> Result<String, String> {
    match Spec::parse(spec)? {
        Spec::Git { url, .. } => newest(ctx, &url, "").map(|(tag, commit)| Spec::Git { url, tag, commit }.text()),
        Spec::Autotools => Ok(spec.to_string()),
        s => {
            let conan = matches!(s, Spec::Conan(_));
            let wanted = if let Spec::Conan(r) = &s { r.split('/').next().unwrap_or(r).to_string() } else { name.to_string() };
            let found = crate::sources::Indexes::load().find(&[wanted], false);
            let newer = |f: &&Found| crate::conda::Version::parse(&f.version).cmp(&crate::conda::Version::parse(&s.version())).is_gt();
            Ok(found.iter().find(|f| f.spec.starts_with("conan:") == conan).filter(newer).map_or(spec.to_string(), |f| f.spec.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_of_cl_for_clang() {
        let t = "set_target_properties(x PROPERTIES\n  INTERFACE_COMPILE_OPTIONS \"/EHsc;-DA;$<$<CONFIG:Debug>:/Zi>\"\n  INTERFACE_LINK_LIBRARIES \"/x\"\n)\n";
        let new = for_clang(t).unwrap();
        assert!(new.ends_with("  INTERFACE_COMPILE_OPTIONS \"$<$<NOT:${organic_gnu}>:/EHsc>;-DA;$<$<CONFIG:Debug>:/Zi>\"\n  INTERFACE_LINK_LIBRARIES \"/x\"\n)\n") && new.starts_with("set(organic_gnu 0)\n"), "{new}");
        assert_eq!((for_clang("INTERFACE_COMPILE_OPTIONS \"-DA\"\n"), for_clang("x\n")), (None, None));
    }

    #[test]
    fn archives_with_cxx() {
        assert!(needs_cxx(b"\0_ZNSt6vectorIiE\0") && needs_cxx(b"x__gxx_personality_seh0"));
        assert!(!needs_cxx(b"!<arch>\nprintf\0_Znothing\0"));
    }

    #[test]
    fn what_conan_says_of_the_standard() {
        assert_eq!(needed_std("ERROR: x\nbotan/3.14.1: Invalid: Current cppstd (14) is lower than the required C++ standard (20).\n").as_deref(), Some("20"));
        assert_eq!((needed_std("ERROR: other"), needed_std("lower than the required C++ standard (20 -s x)")), (None, None));
    }

    #[test]
    fn specs() {
        let sum = "a".repeat(64);
        let commit = "b".repeat(40);
        for (s, name, version) in [
            ("conan:librist/0.2.20".to_string(), "librist", "0.2.20"),
            (format!("https://example.org/dl/zvbi-0.2.44.tar.bz2#sha256={sum}"), "zvbi", "0.2.44"),
            (format!("https://github.com/mpeg5/xevd/archive/refs/tags/v0.8.0.tar.gz#sha256={sum}"), "xevd", "0.8.0"),
            (format!("https://github.com/uavs3/uavs3d.git@1.2#commit={commit}"), "uavs3d", "1.2"),
            ("https://example.org/x/libfoo.zip".to_string(), "libfoo", "0"),
            ("https://example.org/argtable/argtable-2.13/argtable2-13.tar.gz".to_string(), "argtable2", "2.13"),
            ("https://github.com/stoth68000/libklvanc/archive/refs/tags/vid.obe.1.7.0.tar.gz".to_string(), "libklvanc", "1.7.0"),
        ] {
            let p = Spec::parse(&s).unwrap();
            assert_eq!((p.text(), p.name(), p.version()), (s.clone(), name.to_string(), version.to_string()), "{s}");
        }
        // A repository's page.
        assert_eq!(Spec::parse("https://github.com/pkuvcl/davs2").unwrap().text(), "https://github.com/pkuvcl/davs2.git");
        assert_eq!(Spec::parse("https://github.com/pkuvcl/davs2/@1.7").unwrap().text(), "https://github.com/pkuvcl/davs2.git@1.7");
        for bad in ["http://example.org/x.tar.gz", "https://e.org/x.tgz#sha256=12", "https://e.org/x.git#commit=12", "https://e.org/x.git@--upload-pack=x", "ftp://x", "zlib"] {
            assert!(Spec::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn newest_tags() {
        let refs = "1111\tHEAD\n2222\trefs/tags/v1.9\n3333\trefs/tags/v1.10\n4444\trefs/tags/v1.10^{}\n5555\trefs/tags/v2.0-rc1\n6666\trefs/tags/rc-3.0\n7777\trefs/heads/dev\n";
        let v = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(newest_of(refs, ""), v("v1.10", "4444"));
        assert_eq!(newest_of(refs, "v1.9"), v("v1.9", "2222"));
        assert_eq!(newest_of(refs, "dev"), v("dev", "7777"));
        assert_eq!(newest_of(refs, "no"), None);
        assert_eq!(newest_of("1111\tHEAD\n", ""), v("", "1111"));
        assert_eq!(newest_of("", ""), None);
    }

    #[test]
    fn submodules() {
        let git = |u: &str| repository(u).map(|s| s.text());
        assert_eq!(git("https://github.com/a/b/archive/refs/tags/v1.2.tar.gz").as_deref(), Some("https://github.com/a/b.git@v1.2"));
        assert_eq!(git("https://github.com/a/b/archive/v1.2.zip").as_deref(), Some("https://github.com/a/b.git@v1.2"));
        assert_eq!(git("https://code.videolan.org/v/p/-/archive/v7/p-v7.tar.bz2").as_deref(), Some("https://code.videolan.org/v/p.git@v7"));
        assert_eq!(git("https://example.org/archive/p-1.tar.gz"), None);
        let d = std::env::temp_dir().join(format!("organic-sub-{}", std::process::id()));
        std::fs::create_dir_all(d.join("third/x")).unwrap();
        std::fs::write(d.join(".gitmodules"), "[submodule \"x\"]\n\tpath = third/x\n\turl = u\n[submodule \"t\"]\n\tpath = tests/y\n").unwrap();
        assert!(lacks_submodules(&d));
        std::fs::write(d.join("third/x/f"), "").unwrap();
        assert!(!lacks_submodules(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn library_names() {
        let n = |f, m| lib_name(f, if m { Family::Msvc } else { Family::Gnu }).to_string();
        assert_eq!([n("lib/libbs2b.lib", true), n("lib/xeve/xeve.lib", true), n("lib/libx.a", false), n("lib/libx.dll.a", false), n("lib/libx.lib", false)].join(" "), "bs2b xeve x x libx");
        let pc = "Name: x\nLibs: -L${libdir} -lx -lm -pthread -openmp\nLibs.private: -lstdc++ -lws2_32\n";
        assert_eq!(libraries(pc).join(" "), "x m stdc++ ws2_32");
        assert_eq!(without_unix_libraries(pc, &|_| false), "Name: x\nLibs: -L${libdir} -lx\nLibs.private: -lws2_32\n");
        assert_eq!(without_unix_libraries("Libs: -lm\n", &|n| n == "m"), "Libs: -lm\n");
    }

    #[test]
    fn clang_functions() {
        assert!(needs_builtins(b"\0\0foo\0__cpu_model\0"));
        assert!(!needs_builtins(b"\0__cpu\0__security_cookie\0_"));
    }

    #[test]
    fn static_pkg_config_files() {
        let t = "prefix=/x\nName: a\nRequires: b\nRequires.private: c >= 1\nLibs: -L${libdir} -la\nLibs.private: -lws2_32\nCflags: -I${includedir}\n";
        assert_eq!(static_pc(t), "prefix=/x\nName: a\nCflags: -I${includedir}\nLibs: -L${libdir} -la -lws2_32\nRequires: b, c >= 1\n");
        assert_eq!(static_pc("Name: a\nLibs: -la\n"), "Name: a\nLibs: -la\n");
    }

    #[test]
    fn switches_and_ways() {
        assert!(["BUILD_TESTS", "ENABLE_EXAMPLES", "tests", "build-docs", "OAPV_BUILD_TEST", "WITH_BENCHMARKS"].iter().all(|n| extra(n)));
        assert!(["LATEST", "BUILD_SHARED_LIBS", "ENABLE_ASM", "documented", "MANUAL"].iter().all(|n| !extra(n)));
        let d = std::env::temp_dir().join(format!("organic-ways-{}", std::process::id()));
        std::fs::create_dir_all(d.join("build/linux")).unwrap();
        for f in ["build/linux/configure", "Makefile", "meson.build"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let w: Vec<How> = ways(&d).iter().map(|(h, _)| *h).collect();
        assert_eq!(w, [How::Meson, How::Configure, How::Make]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn gccs_on_path() {
        let d = std::env::temp_dir().join(format!("organic-gccs-{}", std::process::id()));
        for n in ["mine", "perls", "other"] {
            std::fs::create_dir_all(d.join(n)).unwrap();
        }
        std::fs::write(d.join("mine/gcc.exe"), "").unwrap();
        std::fs::write(d.join("perls/gcc.exe"), "").unwrap();
        let at = |n: &str| d.join(n).to_string_lossy().into_owned();
        let env = vec![("Path".to_string(), [at("other"), at("mine"), at("perls"), at("mine") + "\\"].join(";"))];
        let (env, others) = without_other_gccs(env);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!((env[0].1.as_str(), others), ([at("other"), at("mine"), at("mine") + "\\"].join(";").as_str(), vec![at("perls")]));
    }

    #[test]
    fn licenses() {
        assert_eq!(license_of_recipe("class A(ConanFile):\n    name = \"a\"\n    license = \"BSD-2-Clause\"\n    url = \"x\"\n"), "BSD-2-Clause");
        assert_eq!(license_of_recipe("\n    license = (\"MIT\",\n        'Zlib')\n    url = \"x\"\n"), "MIT, Zlib");
        assert_eq!(license_of_recipe("\n    name = \"a\"\n"), "");
        assert_eq!(license_of_meson("project('libass', ['c'],\n  version: '1',\n  license: 'ISC',\n  default_options: ['a=b'])\n"), "ISC");
        assert_eq!(license_of_meson("project('p', 'c', license: ['LGPL2.1+', 'MIT'], version: '1')"), "LGPL2.1+, MIT");
        assert_eq!(license_of_meson("project('p')\nx = files('license: a')\n"), "");
    }

    #[test]
    fn libraries_come_and_go() {
        let d = std::env::temp_dir().join(format!("organic-source-{}", std::process::id()));
        let put = |f: &str| {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "").unwrap();
        };
        for f in ["include/a/a.h", "include/z.h", "lib/a.lib", "lib/b.lib"] {
            put(f);
        }
        std::fs::create_dir_all(d.join(PACKAGES)).unwrap();
        std::fs::write(d.join(PACKAGES).join("a"), "conan:a/1\ninclude/a/a.h\ninclude/z.h\nlib/a.lib\n").unwrap();
        std::fs::write(d.join(PACKAGES).join("b"), "conan:b/1\tMIT\ninclude/z.h\nlib/b.lib\n").unwrap();
        assert_eq!(installed(&d), [("a".to_string(), "conan:a/1".to_string()), ("b".to_string(), "conan:b/1".to_string())]);
        assert_eq!((license(&d, "a"), license(&d, "b"), license(&d, "c")), (String::new(), "MIT".to_string(), String::new()));
        uninstall(&d, "a");
        // What b has too stays, folders that are empty go.
        assert_eq!(walk(&d), [".packages/b", "include/z.h", "lib/b.lib"]);
        assert!(!d.join("include/a").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
