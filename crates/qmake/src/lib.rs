//! qmake — GNU-make-compatible build tool, native on Windows.
//!
//! The embedding shell supplies a [`MakeHost`] that runs recipe lines
//! (in-process for POSIX shells) and captures `$(shell ...)` output.
//!
//! Beyond GNU make: `[n/total]` progress counters and a summary on a
//! terminal, Windows Terminal taskbar progress, hints for missing tools,
//! and the dependency chain for missing prerequisites.

mod ar;
mod build;
mod expand;
mod jobserver;
mod paint;
mod parse;
mod report;
mod state;

pub use report::Ran;
use state::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One recipe invocation.
pub struct RunRequest<'a> {
    /// Recipe text after make expansion (possibly several lines joined by
    /// backslash-newline, as make passes it to the shell).
    pub script: &'a str,
    pub cwd: &'a Path,
    /// Full environment for the recipe.
    pub env: &'a [(String, String)],
    /// Value of `$(SHELL)`.
    pub shell: &'a str,
    /// Value of `$(.SHELLFLAGS)`, e.g. `-c` or `-ec`.
    pub shellflags: &'a str,
    /// When set, stdout and stderr go here instead of the terminal
    /// (output synchronisation, `-O`).
    pub capture: Option<&'a mut Vec<u8>>,
    /// The `[n/total]` of a recipe that prints its own line (`@echo CC
    /// x.o`): goes before the first thing it writes to the terminal,
    /// which leaves this empty.
    pub first: Option<&'a std::sync::Arc<std::sync::Mutex<String>>>,
}

pub trait MakeHost: Send + Sync {
    /// Run a recipe; returns its exit status.
    fn run(&self, req: RunRequest<'_>) -> i32;
    /// Run a command for `$(shell ...)`; returns (stdout, status).
    fn capture(&self, cmd: &str, cwd: &Path, env: &[(String, String)], shell: &str, shellflags: &str) -> (Vec<u8>, i32);
    /// Write to make's stdout / stderr (thread-safe, unbuffered).
    fn write_out(&self, data: &[u8]);
    fn write_err(&self, data: &[u8]);
    /// `--log`: write all that comes from now on to this file as well. Without
    /// `all` only what [`MakeHost::log`] gets: make runs inside another one,
    /// which has the rest already.
    fn start_log(&self, _file: &Path, _all: bool) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// Something for that file alone.
    fn log(&self, _data: &[u8]) {}
    /// Remember what runs from now on, for the page that is made from the log
    /// ([`report`]): `note` is for makes inside this one as well.
    fn start_notes(&self) {}
    /// How long the log is now, and the seconds since `start_notes`, if that was called.
    fn noting(&self) -> Option<(u64, f64)> {
        None
    }
    fn note(&self, _ran: Ran) {}
    /// All that was noted.
    fn notes(&self) -> Vec<Ran> {
        Vec::new()
    }
    /// Running with administrator rights?
    fn is_admin(&self) -> bool {
        false
    }
}

/// The same with make's own messages in colour.
struct Painted(Arc<dyn MakeHost>);

impl MakeHost for Painted {
    fn run(&self, req: RunRequest<'_>) -> i32 {
        self.0.run(req)
    }
    fn capture(&self, cmd: &str, cwd: &Path, env: &[(String, String)], shell: &str, shellflags: &str) -> (Vec<u8>, i32) {
        self.0.capture(cmd, cwd, env, shell, shellflags)
    }
    fn write_out(&self, data: &[u8]) {
        self.0.write_out(data);
    }
    fn write_err(&self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        self.0.write_err(text.split_inclusive('\n').map(paint::message).collect::<String>().as_bytes());
    }
    fn is_admin(&self) -> bool {
        self.0.is_admin()
    }
    fn log(&self, data: &[u8]) {
        self.0.log(data);
    }
    fn noting(&self) -> Option<(u64, f64)> {
        self.0.noting()
    }
    fn note(&self, ran: Ran) {
        self.0.note(ran);
    }
}

/// The same with "Entering directory" before the first thing that is written, as GNU
/// make has it: the makefile may turn that off, and what writes nothing says nothing.
struct Announced {
    host: Arc<dyn MakeHost>,
    line: String,
    /// Whether to, as far as the options are known.
    wanted: AtomicBool,
    done: AtomicBool,
    lock: Mutex<()>,
}

impl Announced {
    fn say(&self) {
        if self.done.load(Ordering::Acquire) || !self.wanted.load(Ordering::Relaxed) {
            return;
        }
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.done.load(Ordering::Relaxed) {
            self.host.write_out(self.line.as_bytes());
            self.done.store(true, Ordering::Release);
        }
    }
}

impl MakeHost for Announced {
    fn run(&self, req: RunRequest<'_>) -> i32 {
        self.say();
        self.host.run(req)
    }
    fn capture(&self, cmd: &str, cwd: &Path, env: &[(String, String)], shell: &str, shellflags: &str) -> (Vec<u8>, i32) {
        self.host.capture(cmd, cwd, env, shell, shellflags)
    }
    fn write_out(&self, data: &[u8]) {
        self.say();
        self.host.write_out(data);
    }
    fn write_err(&self, data: &[u8]) {
        self.say();
        self.host.write_err(data);
    }
    fn is_admin(&self) -> bool {
        self.host.is_admin()
    }
    fn log(&self, data: &[u8]) {
        self.host.log(data);
    }
    fn noting(&self) -> Option<(u64, f64)> {
        self.host.noting()
    }
    fn note(&self, ran: Ran) {
        self.host.note(ran);
    }
}

/// Embedder-provided defaults.
#[derive(Clone, Debug, Default)]
pub struct MakeConfig {
    /// Default variable values (origin "default"), e.g. `CC=clang`.
    pub default_vars: Vec<(String, String)>,
}

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

const VERSION: &str = "4.4.1";

const DEFAULT_VARS: &[(&str, &str)] = &[
    ("AR", "ar"),
    ("ARFLAGS", "-rv"),
    ("AS", "as"),
    ("CC", "cc"),
    ("CXX", "c++"),
    ("CPP", "$(CC) -E"),
    ("FC", "f77"),
    ("F77", "$(FC)"),
    ("RM", "rm -f"),
    ("LEX", "lex"),
    ("YACC", "yacc"),
    ("MAKEINFO", "makeinfo"),
    ("TEX", "tex"),
    ("COMPILE.c", "$(CC) $(CFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.cc", "$(CXX) $(CXXFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.cpp", "$(COMPILE.cc)"),
    ("COMPILE.C", "$(COMPILE.cc)"),
    ("COMPILE.s", "$(AS) $(ASFLAGS) $(TARGET_MACH)"),
    ("COMPILE.S", "$(CC) $(ASFLAGS) $(CPPFLAGS) $(TARGET_MACH) -c"),
    ("COMPILE.f", "$(FC) $(FFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.F", "$(FC) $(FFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -c"),
    ("LINK.c", "$(CC) $(CFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.cc", "$(CXX) $(CXXFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.cpp", "$(LINK.cc)"),
    ("LINK.C", "$(LINK.cc)"),
    ("LINK.o", "$(CC) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.f", "$(FC) $(FFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.s", "$(CC) $(ASFLAGS) $(LDFLAGS) $(TARGET_MACH)"),
    ("LINK.S", "$(CC) $(ASFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_MACH)"),
    ("OUTPUT_OPTION", "-o $@"),
    ("PREPROCESS.S", "$(CPP) $(CPPFLAGS)"),
    ("PREPROCESS.F", "$(FC) $(FFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -F"),
    ("PREPROCESS.r", "$(FC) $(FFLAGS) $(RFLAGS) $(TARGET_ARCH) -F"),
    ("LINK.F", "$(FC) $(FFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.r", "$(FC) $(FFLAGS) $(RFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.m", "$(OBJC) $(OBJCFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("LINK.p", "$(PC) $(PFLAGS) $(CPPFLAGS) $(LDFLAGS) $(TARGET_ARCH)"),
    ("COMPILE.r", "$(FC) $(FFLAGS) $(RFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.m", "$(OBJC) $(OBJCFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.p", "$(PC) $(PFLAGS) $(CPPFLAGS) $(TARGET_ARCH) -c"),
    ("COMPILE.mod", "$(M2C) $(M2FLAGS) $(MODFLAGS) $(TARGET_ARCH)"),
    ("COMPILE.def", "$(M2C) $(M2FLAGS) $(DEFFLAGS) $(TARGET_ARCH)"),
    ("LINT.c", "$(LINT) $(LINTFLAGS) $(CPPFLAGS) $(TARGET_ARCH)"),
    ("LEX.l", "$(LEX) $(LFLAGS) -t"),
    ("LEX.m", "$(LEX) $(LFLAGS) -t"),
    ("YACC.y", "$(YACC) $(YFLAGS)"),
    ("YACC.m", "$(YACC) $(YFLAGS)"),
    ("F77FLAGS", "$(FFLAGS)"),
    ("OBJC", "cc"),
    ("PC", "pc"),
    ("M2C", "m2c"),
    ("LINT", "lint"),
    ("CTANGLE", "ctangle"),
    ("CWEAVE", "cweave"),
    ("TANGLE", "tangle"),
    ("WEAVE", "weave"),
    ("TEXI2DVI", "texi2dvi"),
];

/// GNU make's built-in suffix rules, `(from, to, recipe)`; `to` is empty
/// for programs. They apply while both suffixes are in .SUFFIXES. Left out
/// are those for libraries' members, RCS and SCCS.
const SUFFIX_RULES: &[(&str, &str, &str)] = &[
    (".o", "", "$(LINK.o) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".c", "", "$(LINK.c) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".cc", "", "$(LINK.cc) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".C", "", "$(LINK.C) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".cpp", "", "$(LINK.cpp) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".p", "", "$(LINK.p) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".f", "", "$(LINK.f) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".F", "", "$(LINK.F) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".m", "", "$(LINK.m) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".r", "", "$(LINK.r) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".s", "", "$(LINK.s) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".S", "", "$(LINK.S) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".mod", "", "$(COMPILE.mod) -o $@ -e $@ $^"),
    (".sh", "", "cat $< >$@ \n chmod a+x $@"),
    (".c", ".o", "$(COMPILE.c) $(OUTPUT_OPTION) $<"),
    (".cc", ".o", "$(COMPILE.cc) $(OUTPUT_OPTION) $<"),
    (".C", ".o", "$(COMPILE.C) $(OUTPUT_OPTION) $<"),
    (".cpp", ".o", "$(COMPILE.cpp) $(OUTPUT_OPTION) $<"),
    (".p", ".o", "$(COMPILE.p) $(OUTPUT_OPTION) $<"),
    (".f", ".o", "$(COMPILE.f) $(OUTPUT_OPTION) $<"),
    (".F", ".o", "$(COMPILE.F) $(OUTPUT_OPTION) $<"),
    (".m", ".o", "$(COMPILE.m) $(OUTPUT_OPTION) $<"),
    (".r", ".o", "$(COMPILE.r) $(OUTPUT_OPTION) $<"),
    (".s", ".o", "$(COMPILE.s) -o $@ $<"),
    (".S", ".o", "$(COMPILE.S) -o $@ $<"),
    (".mod", ".o", "$(COMPILE.mod) -o $@ $<"),
    (".c", ".ln", "$(LINT.c) -C$* $<"),
    (".y", ".ln", "$(YACC.y) $< \n $(LINT.c) -C$* y.tab.c \n $(RM) y.tab.c"),
    (".l", ".ln", "@$(RM) $*.c\n $(LEX.l) $< > $*.c\n$(LINT.c) -i $*.c -o $@\n $(RM) $*.c"),
    (".y", ".c", "$(YACC.y) $< \n mv -f y.tab.c $@"),
    (".l", ".c", "@$(RM) $@ \n $(LEX.l) $< > $@"),
    (".w", ".c", "$(CTANGLE) $< - $@"),
    (".l", ".r", "$(LEX.l) $< > $@ \n mv -f lex.yy.r $@"),
    (".ym", ".m", "$(YACC.m) $< \n mv -f y.tab.c $@"),
    (".F", ".f", "$(PREPROCESS.F) $(OUTPUT_OPTION) $<"),
    (".r", ".f", "$(PREPROCESS.r) $(OUTPUT_OPTION) $<"),
    (".S", ".s", "$(PREPROCESS.S) $< > $@"),
    (".def", ".sym", "$(COMPILE.def) -o $@ $<"),
    (".web", ".p", "$(TANGLE) $<"),
    (".tex", ".dvi", "$(TEX) $<"),
    (".texinfo", ".dvi", "$(TEXI2DVI) $(TEXI2DVI_FLAGS) $<"),
    (".texi", ".dvi", "$(TEXI2DVI) $(TEXI2DVI_FLAGS) $<"),
    (".txinfo", ".dvi", "$(TEXI2DVI) $(TEXI2DVI_FLAGS) $<"),
    (".texinfo", ".info", "$(MAKEINFO) $(MAKEINFO_FLAGS) $< -o $@"),
    (".texi", ".info", "$(MAKEINFO) $(MAKEINFO_FLAGS) $< -o $@"),
    (".txinfo", ".info", "$(MAKEINFO) $(MAKEINFO_FLAGS) $< -o $@"),
    (".w", ".tex", "$(CWEAVE) $< - $@"),
    (".web", ".tex", "$(WEAVE) $<"),
];

/// Its built-in pattern rules, which .SUFFIXES doesn't touch.
const PATTERN_RULES: &[(&str, &str, &str)] = &[
    // GNU make's has no U, real dates in the archive. But the ar of MinGW and
    // LLVM leaves dates out by default, and then make always does it again.
    ("(%)", "%", "$(AR) $(ARFLAGS)$(if $(filter default,$(origin ARFLAGS)),U) $@ $<"),
    ("%.out", "%", "@rm -f $@ \n cp $< $@"),
    ("%.c", "%.w %.ch", "$(CTANGLE) $^ $@"),
    ("%.tex", "%.w %.ch", "$(CWEAVE) $^ $@"),
];

/// What GNU make doesn't have: tried when nothing else makes the target, so
/// they can't take the place of a makefile's own rule.
const EXTRA_RULES: &[(&str, &str, &str)] = &[
    (".cxx", ".o", "$(COMPILE.cc) $(OUTPUT_OPTION) $<"),
    (".f90", ".o", "$(COMPILE.f) $(OUTPUT_OPTION) $<"),
    (".F90", ".o", "$(COMPILE.F) $(OUTPUT_OPTION) $<"),
    (".o", ".exe", "$(LINK.o) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".c", ".exe", "$(LINK.c) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".cpp", ".exe", "$(LINK.cpp) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
    (".cc", ".exe", "$(LINK.cc) $^ $(LOADLIBES) $(LDLIBS) -o $@"),
];

struct Cli {
    makefiles: Vec<String>,
    dirs: Vec<String>,
    jobs: Option<usize>,
    jobserver_auth: Option<String>,
    goals: Vec<String>,
    assigns: Vec<String>,
    evals: Vec<String>,
    progress: Option<bool>,
    version: bool,
    help: bool,
    log: Option<String>,
}

fn help_text(prog: &str) -> String {
    format!(
        "Usage: {prog} [options] [target] ...\n\
Options:\n\
  -B, --always-make           Unconditionally make all targets.\n\
  -C DIR, --directory=DIR     Change to DIR before doing anything.\n\
  -e, --environment-overrides Environment variables override makefiles.\n\
  -E STRING, --eval=STRING    Evaluate STRING as a makefile statement.\n\
  -f FILE, --file=FILE        Read FILE as a makefile.\n\
  -i, --ignore-errors         Ignore errors from recipes.\n\
  -j [N], --jobs[=N]          Allow N jobs at once; all CPUs with no arg.\n\
  -k, --keep-going            Keep going when some targets can't be made.\n\
                              (On a terminal make goes on by itself with the files\n\
                              that don't need what failed; -S or QMAKE_KEEP_GOING=0:\n\
                              stop at the first error.)\n\
  -n, --just-print, --dry-run Don't actually run any recipe; just print them.\n\
  -o FILE, --old-file=FILE    Consider FILE to be very old.\n\
  -O[TYPE], --output-sync[=TYPE]  Synchronize output of parallel jobs.\n\
  -p, --print-data-base       Print make's internal database.\n\
  -q, --question              Run no recipe; exit status says if up to date.\n\
  -r, --no-builtin-rules      Disable the built-in implicit rules.\n\
  -s, --silent, --quiet       Don't echo recipes.\n\
  -t, --touch                 Touch targets instead of remaking them.\n\
  -v, --version               Print the version number of make and exit.\n\
  -w, --print-directory       Print the current directory.\n\
  --no-print-directory        Turn off -w.\n\
  -W FILE, --what-if=FILE     Consider FILE to be infinitely new.\n\
  --warn-undefined-variables  Warn when an undefined variable is referenced.\n\
  (NO_COLOR or QMAKE_COLOR=0: without colours)\n\
  --log[=FILE]                Write everything to FILE (make.log) as well, with the\n\
                              commands that don't show (@, -s) and the result.\n\
                              With FILE.html also a page with the errors, the times\n\
                              and the log, made from FILE.log at the end.\n\
  --progress / --no-progress  [n/total] counters and summary (default: on a terminal;\n\
                              QMAKE_PROGRESS=0/1 in the environment also works).\n\
\n\
qmake: GNU Make {VERSION} compatible, native Windows build (qpsh).\n"
    )
}

const LONG_OPTIONS: &[&str] = &[
    "always-make", "assume-new", "assume-old", "check-symlink-times", "debug", "directory", "dry-run", "environment-overrides", "eval", "file", "help",
    "ignore-errors", "include-dir", "jobs", "jobserver-auth", "jobserver-fds", "just-print", "keep-going", "load-average", "makefile", "max-load", "new-file",
    "no-builtin-rules", "no-builtin-variables", "no-keep-going", "no-print-directory", "no-progress", "no-shuffle", "no-silent", "old-file", "output-sync",
    "print-data-base", "print-directory", "progress", "question", "quiet", "recon", "shuffle", "silent", "stop", "touch", "trace", "version",
    "warn-undefined-variables", "what-if",
];

/// The option that `name` is short for, as `--no-print` is.
fn full_option(name: &str) -> Result<&str, String> {
    let mut found = LONG_OPTIONS.iter().filter(|o| o.starts_with(name));
    match (found.next(), found.next()) {
        _ if LONG_OPTIONS.contains(&name) => Ok(name),
        (Some(o), None) => Ok(o),
        (Some(_), Some(_)) => Err(format!("option '--{name}' is ambiguous")),
        _ => Ok(name),
    }
}

fn parse_cli(args: &[String], opts: &mut Opts, from_makeflags: bool) -> Result<Cli, String> {
    let mut cli = Cli { makefiles: vec![], dirs: vec![], jobs: None, jobserver_auth: None, goals: vec![], assigns: vec![], evals: vec![], progress: None, version: false, help: false, log: None };
    let mut i = 0;
    let mut only_assigns = false;
    let need = |i: &mut usize, opt: &str| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("option requires an argument -- '{opt}'"))
    };
    while i < args.len() {
        let a = args[i].clone();
        if only_assigns || (!a.starts_with('-') || a == "-") {
            if a.contains('=') && !a.starts_with('=') {
                cli.assigns.push(a);
            } else if !from_makeflags {
                cli.goals.push(Make::plain_name(&a).to_string());
            }
            i += 1;
            continue;
        }
        if a == "--" {
            only_assigns = true;
            i += 1;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let name = match full_option(name) {
                Err(_) if from_makeflags => name,
                r => r?,
            };
            let take = |i: &mut usize| -> Result<String, String> {
                match &val {
                    Some(v) => Ok(v.clone()),
                    None => need(i, name),
                }
            };
            match name {
                "file" | "makefile" => cli.makefiles.push(take(&mut i)?),
                "directory" => cli.dirs.push(take(&mut i)?),
                "jobs" => cli.jobs = Some(val.as_deref().and_then(|v| v.parse().ok()).unwrap_or(0)),
                "jobserver-auth" | "jobserver-fds" => cli.jobserver_auth = val.clone(),
                "keep-going" => (opts.keep_going, opts.stop) = (true, false),
                "no-keep-going" | "stop" => (opts.keep_going, opts.stop) = (false, true),
                "just-print" | "dry-run" | "recon" => opts.dry_run = true,
                "silent" | "quiet" => opts.silent = true,
                "no-silent" => opts.silent = false,
                "ignore-errors" => opts.ignore_errors = true,
                "always-make" => opts.always_make = true,
                "question" => opts.question = true,
                "touch" => opts.touch = true,
                "environment-overrides" => opts.env_override = true,
                "no-builtin-rules" => opts.no_builtin_rules = true,
                "no-builtin-variables" => {
                    opts.no_builtin_vars = true;
                    opts.no_builtin_rules = true;
                }
                "print-directory" => opts.print_dir = Some(true),
                "no-print-directory" => opts.print_dir = Some(false),
                "output-sync" => opts.output_sync = val.as_deref() != Some("none"),
                "old-file" | "assume-old" => opts.old_files.push(take(&mut i)?),
                "what-if" | "new-file" | "assume-new" => opts.new_files.push(take(&mut i)?),
                "print-data-base" => opts.print_db = true,
                "trace" => opts.trace = true,
                "debug" => opts.debug = true,
                "check-symlink-times" => opts.check_symlinks = true,
                "warn-undefined-variables" => opts.warn_undefined = true,
                "eval" => cli.evals.push(take(&mut i)?),
                "include-dir" => opts.include_dirs.push(take(&mut i)?),
                "load-average" | "max-load" | "shuffle" | "no-shuffle" => {}
                "version" => cli.version = true,
                "help" => cli.help = true,
                // (Only ours.)
                "log" if !from_makeflags => cli.log = Some(val.clone().filter(|v| !v.is_empty()).unwrap_or_else(|| "make.log".into())),
                "progress" => cli.progress = Some(true),
                "no-progress" => cli.progress = Some(false),
                _ => {
                    if !from_makeflags {
                        return Err(format!("unrecognized option '--{name}'"));
                    }
                }
            }
            i += 1;
            continue;
        }
        // Short options, possibly bundled: -ks, -j8, -fFILE.
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            let rest: String = chars[k + 1..].iter().collect();
            let arg = |i: &mut usize| -> Result<String, String> { if !rest.is_empty() { Ok(rest.clone()) } else { need(i, &c.to_string()) } };
            match c {
                'f' => {
                    cli.makefiles.push(arg(&mut i)?);
                    break;
                }
                'C' => {
                    cli.dirs.push(arg(&mut i)?);
                    break;
                }
                'o' => {
                    opts.old_files.push(arg(&mut i)?);
                    break;
                }
                'W' => {
                    opts.new_files.push(arg(&mut i)?);
                    break;
                }
                'I' => {
                    opts.include_dirs.push(arg(&mut i)?);
                    break;
                }
                'E' => {
                    cli.evals.push(arg(&mut i)?);
                    break;
                }
                'j' => {
                    if !rest.is_empty() {
                        cli.jobs = Some(rest.parse().unwrap_or(0));
                    } else if let Some(n) = args.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                        cli.jobs = Some(n);
                        i += 1;
                    } else {
                        cli.jobs = Some(0);
                    }
                    break;
                }
                'l' => {
                    if rest.is_empty() && args.get(i + 1).is_some_and(|s| s.parse::<f64>().is_ok()) {
                        i += 1;
                    }
                    break;
                }
                'O' => {
                    opts.output_sync = rest != "none";
                    break;
                }
                'k' => (opts.keep_going, opts.stop) = (true, false),
                'S' => (opts.keep_going, opts.stop) = (false, true),
                'n' => opts.dry_run = true,
                's' => opts.silent = true,
                'i' => opts.ignore_errors = true,
                'B' => opts.always_make = true,
                'q' => opts.question = true,
                't' => opts.touch = true,
                'e' => opts.env_override = true,
                'r' => opts.no_builtin_rules = true,
                'R' => {
                    opts.no_builtin_vars = true;
                    opts.no_builtin_rules = true;
                }
                'w' => opts.print_dir = Some(true),
                'p' => opts.print_db = true,
                'd' => opts.debug = true,
                'L' => opts.check_symlinks = true,
                'v' => cli.version = true,
                'h' => cli.help = true,
                'b' | 'm' => {}
                _ => {
                    if !from_makeflags {
                        return Err(format!("invalid option -- '{c}'"));
                    }
                }
            }
            k += 1;
        }
        i += 1;
    }
    Ok(cli)
}

/// Split MAKEFLAGS into words, honouring `\ ` escapes.
fn split_makeflags(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    // First word of single letters without a dash (GNU style).
    if let Some(f) = out.first_mut() {
        if !f.starts_with('-') && !f.contains('=') {
            f.insert(0, '-');
        }
    }
    out
}

fn new_make(host: Arc<dyn MakeHost>, cwd: PathBuf, env: Vec<(String, String)>, opts: Opts, level: u32, progname: &str) -> Make {
    Make {
        vars: VarTable::new(),
        target_vars: Default::default(),
        pattern_vars: Vec::new(),
        targets: Default::default(),
        target_order: Vec::new(),
        pattern_rules: Vec::new(),
        builtin_rules: Vec::new(),
        builtin_suffixes: Vec::new(),
        extra_suffixes: Vec::new(),
        suffix_rules: Vec::new(),
        vpaths: Vec::new(),
        vpath_all: Vec::new(),
        default_goal: None,
        cwd,
        env,
        host,
        opts,
        level,
        progname: progname.to_string(),
        colors: false,
        makefiles: Vec::new(),
        missing_includes: Vec::new(),
        phony: Default::default(),
        precious: Default::default(),
        intermediate: Default::default(),
        secondary: Default::default(),
        silent_targets: Default::default(),
        ignore_targets: Default::default(),
        all_silent: false,
        all_ignore: false,
        all_secondary: false,
        kept: Default::default(),
        all_kept: false,
        any_private: false,
        any_extra: false,
        call_args: 0,
        not_parallel: false,
        carry_on: false,
        oneshell: false,
        export_all: false,
        delete_on_error: false,
        second_expansion: false,
        found: Default::default(),
        jobserver: None,
        posix: false,
        auto: None,
        scope: Vec::new(),
        locals: Vec::new(),
        expanding: Vec::new(),
        for_shell: 0,
        prereqs: Default::default(),
        depth: 0,
        fatal: None,
        pos: (Arc::from("<command-line>"), 0),
        mtimes: Default::default(),
        restarts: 0,
        clock_skew: std::sync::atomic::AtomicBool::new(false),
        considered: Default::default(),
        include_at: Default::default(),
    }
}

fn builtin_recipe(r: &str) -> Recipe {
    Recipe { lines: r.split('\n').map(|l| l.trim_start().to_string()).collect(), file: Arc::from("<builtin>"), line: 0 }
}

fn builtin_suffix_rules(rules: &[(&str, &str, &str)]) -> Vec<(String, String, Recipe)> {
    rules.iter().map(|(from, to, r)| (from.to_string(), to.to_string(), builtin_recipe(r))).collect()
}

fn builtin_pattern_rules() -> Vec<PatternRule> {
    PATTERN_RULES
        .iter()
        .map(|(t, d, r)| PatternRule {
            targets: vec![t.to_string()],
            deps: d.split(' ').map(|d| d.to_string()).collect(),
            order_only: Vec::new(),
            recipe: Some(builtin_recipe(r)),
            terminal: false,
            extra: false,
            again: false,
        })
        .collect()
}

struct Env<'a> {
    cli: &'a Cli,
    mf: &'a Cli,
    opts: Opts,
    js: Option<Arc<jobserver::JobServer>>,
    entering: Arc<Announced>,
    env: &'a [(String, String)],
    cwd: PathBuf,
    host: Arc<dyn MakeHost>,
    cfg: &'a MakeConfig,
    level: u32,
    prog: &'a str,
    make_cmd: &'a str,
    progress: bool,
    carry_on: bool,
    /// Its stdout is a terminal, for which there may be colours.
    colors: bool,
}

/// Entry point: `args[0]` is the program name.
/// A makefile read from standard input, stored in the temp folder.
struct TempMakefile {
    path: std::path::PathBuf,
    name: String,
}

impl TempMakefile {
    fn create(data: &[u8]) -> std::io::Result<TempMakefile> {
        let dir = qcore::temp_dir();
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) ^ ((std::process::id() as u64) << 20);
        let chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        loop {
            let mut n = String::from("Gm");
            for _ in 0..6 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                n.push(chars[(seed % chars.len() as u64) as usize] as char);
            }
            let path = dir.join(&n);
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    std::io::Write::write_all(&mut f, data)?;
                    return Ok(TempMakefile { name: qcore::display_path(&path), path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TempMakefile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn main(args: &[String], ctx: &mut qcore::Ctx, host: Arc<dyn MakeHost>, cfg: &MakeConfig) -> i32 {
    let prog = args.first().map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s).trim_end_matches(".exe").to_string()).unwrap_or_else(|| "make".into());
    let make_cmd = args.first().cloned().unwrap_or_else(|| "make".into());
    let env: Vec<(String, String)> = ctx.env.to_vec();
    let getenv = |k: &str| env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let level: u32 = getenv("MAKELEVEL").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let pfx = if level > 0 { format!("{prog}[{level}]") } else { prog.clone() };
    let say_err = |m: &str| host.write_err(format!("{pfx}: {m}\n").as_bytes());

    // MAKEFLAGS from a parent make first, then our own arguments.
    let mut opts = Opts { jobs: 1, ..Default::default() };
    let mf_words = getenv("MAKEFLAGS").map(|s| split_makeflags(&s)).unwrap_or_default();
    let mf = match parse_cli(&mf_words, &mut opts, true) {
        Ok(c) => c,
        Err(_) => Cli { makefiles: vec![], dirs: vec![], jobs: None, jobserver_auth: None, goals: vec![], assigns: vec![], evals: vec![], progress: None, version: false, help: false, log: None },
    };
    let mut cli = match parse_cli(&args[1.min(args.len())..], &mut opts, false) {
        Ok(c) => c,
        Err(e) => {
            say_err(&e);
            host.write_err(help_text(&prog).as_bytes());
            return 2;
        }
    };
    if cli.help {
        host.write_out(help_text(&prog).as_bytes());
        return 0;
    }
    // --log; QMAKE_LOG says that this make runs inside one that has a log.
    let outer = getenv("QMAKE_LOG").filter(|v| !v.is_empty());
    let started = std::time::Instant::now();
    let logging = outer.is_none() && cli.log.is_some();
    let mut page: Option<(PathBuf, PathBuf)> = None;
    if let Some(f) = outer.as_ref().or(cli.log.as_ref()) {
        let mut file = qcore::resolve(ctx.cwd, f);
        if logging && file.extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm")) {
            let log = file.with_extension("log");
            page = Some((std::mem::replace(&mut file, log.clone()), log));
        }
        if let Err(e) = host.start_log(&file, logging) {
            say_err(&format!("{}: {}", qcore::display_path(&file), qcore::strerror(&e)));
            return 2;
        }
        if logging {
            if page.is_some() {
                host.start_notes();
            }
            host.log(format!("# {} {}\n# in {}\n", prog, args[1.min(args.len())..].join(" "), qcore::display_path(ctx.cwd)).as_bytes());
        }
    }
    // `-f -`: like GNU make, copy standard input to a temporary makefile
    // (its name shows in messages and MAKEFILE_LIST), removed at the end.
    let _stdin_makefile = if cli.makefiles.iter().any(|f| f == "-") {
        let mut data = Vec::new();
        let _ = std::io::Read::read_to_end(&mut ctx.stdin, &mut data);
        match TempMakefile::create(&data) {
            Ok(t) => {
                for f in cli.makefiles.iter_mut().filter(|f| *f == "-") {
                    *f = t.name.clone();
                }
                Some(t)
            }
            Err(e) => {
                say_err(&format!("cannot store makefile from stdin to a temporary file: {e}"));
                return 2;
            }
        }
    } else {
        None
    };
    if cli.version {
        host.write_out(format!("GNU Make {VERSION} (qmake, native Windows build)\nBuilt for x86_64-pc-windows-msvc\nLicense: EUPL-1.2\n").as_bytes());
        return 0;
    }
    let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    // Jobs: explicit -j wins; else inherit the parent's jobserver.
    let mut js: Option<Arc<jobserver::JobServer>> = None;
    match cli.jobs {
        Some(n) => {
            opts.jobs = if n == 0 { ncpu } else { n };
            if mf.jobserver_auth.is_some() && level > 0 && opts.jobs > 1 {
                say_err(&format!("warning: -j{} forced in submake: resetting jobserver mode.", opts.jobs));
            }
        }
        None => {
            if let Some(auth) = &mf.jobserver_auth {
                js = jobserver::JobServer::open(auth).map(Arc::new);
                if js.is_none() {
                    say_err("warning: jobserver unavailable: using -j1.  Add '+' to parent make rule.");
                    opts.jobs = 1;
                } else {
                    opts.jobs = mf.jobs.filter(|&n| n > 0).unwrap_or(2);
                }
            } else {
                opts.jobs = mf.jobs.map(|n| if n == 0 { ncpu } else { n }).unwrap_or(1);
            }
        }
    }
    if js.is_none() && opts.jobs > 1 {
        js = jobserver::JobServer::create(opts.jobs - 1).map(Arc::new);
    }

    // Working directory.
    let mut cwd = ctx.cwd.to_path_buf();
    for d in &cli.dirs {
        cwd = qcore::resolve(&cwd, d);
    }
    if !cwd.is_dir() {
        say_err(&format!("*** {}: No such file or directory.  Stop.", qcore::display_path(&cwd)));
        return 2;
    }
    let cwd = PathBuf::from(qcore::normalize(&qcore::display_path(&cwd)));
    let progress = cli.progress.or_else(|| getenv("QMAKE_PROGRESS").map(|v| v != "0")).unwrap_or(ctx.stdout_tty) && !opts.silent && !opts.question;
    let carry_on = getenv("QMAKE_KEEP_GOING").map(|v| v != "0").unwrap_or(ctx.stdout_tty) && !opts.keep_going && !opts.stop && !opts.question && !opts.touch && !opts.dry_run;

    let colors = !getenv("NO_COLOR").is_some_and(|v| !v.is_empty()) && !getenv("QMAKE_COLOR").is_some_and(|v| v == "0");
    let host: Arc<dyn MakeHost> = if colors && ctx.host.is_tty(2) { Arc::new(Painted(host)) } else { host };
    let colors = colors && ctx.stdout_tty;

    let dir_msg = |what: &str| {
        let m = format!("{pfx}: {what} directory '{}'", qcore::display_path(&cwd));
        format!("{}\n", if colors { paint::dim(&m) } else { m })
    };
    let wanted = AtomicBool::new(print_dir(&opts, &cli, level));
    let entering = Arc::new(Announced { host: host.clone(), line: dir_msg("Entering"), wanted, done: AtomicBool::new(false), lock: Mutex::new(()) });
    let e = Env { cli: &cli, mf: &mf, opts, js, env: &env, cwd: cwd.clone(), host: entering.clone(), entering: entering.clone(), cfg, level, prog: &prog, make_cmd: &make_cmd, progress, carry_on, colors };
    let st = run(&e);
    if entering.done.load(Ordering::Acquire) {
        host.write_out(dir_msg("Leaving").as_bytes());
    }
    if logging {
        let secs = started.elapsed().as_secs_f64();
        host.log(format!("# {prog} ended with status {st} after {secs:.1} s\n").as_bytes());
        if let Some((page, log)) = page {
            let command = format!("{prog} {}", args[1.min(args.len())..].join(" "));
            let made = std::fs::read(&log).and_then(|t| {
                let log = String::from_utf8_lossy(&t);
                std::fs::write(&page, report::page(&report::About { command, dir: qcore::display_path(&cwd), status: st, secs, log: &log, ran: host.notes() }))
            });
            if let Err(e) = made {
                host.write_err(format!("{pfx}: {}: {}\n", qcore::display_path(&page), qcore::strerror(&e)).as_bytes());
            }
        }
    }
    st
}

/// Whether to say which directory make works in.
fn print_dir(opts: &Opts, cli: &Cli, level: u32) -> bool {
    opts.print_dir.unwrap_or(!opts.silent && (level > 0 || !cli.dirs.is_empty()))
}

/// Folders that `-I` in `text`, the value of MAKEFLAGS, gives.
fn include_dirs(text: &str) -> Vec<String> {
    let mut o = Opts::default();
    let _ = parse_cli(&split_makeflags(text), &mut o, true);
    o.include_dirs
}

/// The options a makefile gave itself: `MAKEFLAGS += -j8 --no-builtin-rules`.
fn own_options(m: &mut Make, e: &Env, text: &str) {
    let mut o = m.opts.clone();
    o.include_dirs.clear();
    // `+=` puts them after the variables of the command line (`-- X=1 -k`).
    let mut args = split_makeflags(text);
    if let Some(p) = args.iter().position(|w| w == "--") {
        let mut vars = args.split_off(p);
        let n = vars[1..].iter().position(|w| w.starts_with('-')).map_or(vars.len(), |n| n + 1);
        args.extend(vars.split_off(n));
        args.append(&mut vars);
    }
    let Ok(cli) = parse_cli(&args, &mut o, true) else { return };
    for (i, d) in m.opts.include_dirs.iter().enumerate() {
        if !o.include_dirs.contains(d) {
            o.include_dirs.insert(i, d.clone());
        }
    }
    let was = std::mem::replace(&mut m.opts, o);
    m.opts.print_dir = was.print_dir.or(m.opts.print_dir);
    if m.opts.no_builtin_rules && !was.no_builtin_rules {
        m.builtin_rules.clear();
        if m.vars.get(".SUFFIXES").is_some_and(|v| v.origin == Origin::Default) {
            m.vars.insert(".SUFFIXES".into(), VarDef::new(String::new(), false, Origin::Default));
        }
    }
    if m.opts.no_builtin_vars && !was.no_builtin_vars {
        for k in DEFAULT_VARS.iter().map(|(k, _)| *k).chain(e.cfg.default_vars.iter().map(|(k, _)| k.as_str())) {
            if m.vars.get(k).is_some_and(|v| v.origin == Origin::Default) {
                m.vars.remove(k);
            }
        }
    }
    // The command line's -j goes first.
    if let Some(n) = cli.jobs.filter(|_| e.cli.jobs.is_none()) {
        let n = if n == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) } else { n };
        if n != was.jobs {
            if e.mf.jobserver_auth.is_some() {
                m.err(&format!("warning: -j{n} forced in makefile: resetting jobserver mode."));
            }
            m.opts.jobs = n;
            m.jobserver = if n > 1 { jobserver::JobServer::create(n - 1).map(Arc::new) } else { None };
            match &m.jobserver {
                Some(j) => m.vars.insert("\u{1}jobserver".into(), VarDef::new(j.name.clone(), false, Origin::Automatic)),
                None => m.vars.remove("\u{1}jobserver"),
            };
        }
    }
    e.entering.wanted.store(print_dir(&m.opts, e.cli, e.level), Ordering::Relaxed);
}

fn setup(e: &Env, restarts: u32) -> Result<(Make, bool), i32> {
    let opts = &e.opts;
    let mut m = new_make(e.host.clone(), e.cwd.clone(), e.env.to_vec(), opts.clone(), e.level, e.prog);
    m.restarts = restarts;
    if !opts.no_builtin_vars {
        for (k, v) in DEFAULT_VARS {
            m.vars.insert(k.to_string(), VarDef::new(v.to_string(), true, Origin::Default));
        }
        for (k, v) in &e.cfg.default_vars {
            m.vars.insert(k.clone(), VarDef::new(v.clone(), true, Origin::Default));
        }
        m.builtin_rules = builtin_pattern_rules();
        m.builtin_suffixes = builtin_suffix_rules(SUFFIX_RULES);
        m.extra_suffixes = builtin_suffix_rules(EXTRA_RULES);
    }
    let simple = |m: &mut Make, k: &str, v: String, o: Origin| {
        m.vars.insert(k.to_string(), VarDef::new(v, false, o));
    };
    simple(&mut m, ".SUFFIXES", if opts.no_builtin_rules { String::new() } else { parse::DEFAULT_SUFFIXES.to_string() }, Origin::Default);
    for (k, v) in e.env {
        if k.is_empty() || matches!(k.as_str(), "SHELL" | "MAKEFLAGS" | "MFLAGS" | "MAKELEVEL" | "MAKEOVERRIDES") {
            continue;
        }
        let mut d = VarDef::new(v.clone(), true, if opts.env_override { Origin::EnvOverride } else { Origin::Environment });
        // (Commands get it with the value that the makefile may give it.)
        d.export = Some(true);
        m.vars.insert(k.clone(), d);
    }
    simple(&mut m, "SHELL", "/bin/sh".into(), Origin::Default);
    simple(&mut m, ".SHELLFLAGS", "-c".into(), Origin::Default);
    simple(&mut m, "MAKE", e.make_cmd.to_string(), Origin::Default);
    simple(&mut m, "MAKE_COMMAND", e.make_cmd.to_string(), Origin::Default);
    simple(&mut m, "MAKE_VERSION", VERSION.into(), Origin::Default);
    simple(&mut m, "MAKE_HOST", "x86_64-pc-windows-msvc".into(), Origin::Default);
    simple(&mut m, "MAKELEVEL", e.level.to_string(), Origin::Environment);
    simple(&mut m, "CURDIR", qcore::display_path(&e.cwd), Origin::File);
    simple(&mut m, "MAKECMDGOALS", e.cli.goals.join(" "), Origin::Default);
    simple(&mut m, "MAKE_RESTARTS", if restarts > 0 { restarts.to_string() } else { String::new() }, Origin::Default);
    simple(&mut m, ".FEATURES", "target-specific order-only second-expansion else-if shortest-stem undefine oneshell nocomment grouped-target extra-prereqs notintermediate shell-export archives jobserver output-sync check-symlink".into(), Origin::Default);
    simple(&mut m, ".RECIPEPREFIX", String::new(), Origin::Default);
    simple(&mut m, "MAKEFILE_LIST", String::new(), Origin::File);
    // GNU make's list for Windows.
    simple(&mut m, ".LIBPATTERNS", "lib%.dll.a %.dll.a lib%.a %.lib lib%.dll %.dll".into(), Origin::Default);
    simple(&mut m, ".INCLUDE_DIRS", opts.include_dirs.join(" "), Origin::Default);
    m.jobserver = e.js.clone();
    if let Some(j) = &e.js {
        simple(&mut m, "\u{1}jobserver", j.name.clone(), Origin::Automatic);
    }
    m.colors = e.colors;
    m.carry_on = e.carry_on;
    simple(&mut m, "\u{1}progress", if e.progress { "1".into() } else { "0".into() }, Origin::Automatic);
    for a in e.mf.assigns.iter().chain(e.cli.assigns.iter()) {
        if let Some((name, op, value)) = parse::find_assign(a) {
            let name = name.trim().to_string();
            m.assign(&name, op, value, Origin::CommandLine);
        }
    }
    let mflags = m.makeflags();
    simple(&mut m, "MAKEFLAGS", mflags.clone(), Origin::File);
    simple(&mut m, "MFLAGS", build::mflags(&mflags), Origin::File);
    for (i, ev) in e.cli.evals.iter().enumerate() {
        if let Err(err) = m.parse_text(ev, Arc::from("--eval"), i + 1) {
            m.err(&err.0);
            return Err(2);
        }
    }
    if let Some(list) = e.env.iter().find(|(k, _)| k == "MAKEFILES").map(|(_, v)| v.clone()) {
        for f in list.split_whitespace() {
            let dg = m.default_goal.clone();
            let _ = m.read_makefile(f);
            m.default_goal = dg;
        }
    }
    let mut found_any = false;
    if e.cli.makefiles.is_empty() {
        // The file system ignores case: use the name as it is on disk.
        let on_disk: Vec<String> = std::fs::read_dir(&e.cwd)
            .map(|rd| rd.flatten().map(|d| d.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let pick = ["GNUmakefile", "makefile", "Makefile"]
            .iter()
            .find_map(|n| on_disk.iter().find(|d| d == n))
            .or_else(|| ["GNUmakefile", "makefile", "Makefile"].iter().find_map(|n| on_disk.iter().find(|d| d.eq_ignore_ascii_case(n))))
            .cloned();
        for n in pick.iter().map(|s| s.as_str()) {
            match m.read_makefile(n) {
                Ok(true) => {
                    found_any = true;
                    break;
                }
                Ok(false) => {}
                Err(err) => {
                    m.err(&err.0);
                    return Err(2);
                }
            }
        }
    } else {
        for f in &e.cli.makefiles {
            match m.read_makefile(f) {
                Ok(true) => found_any = true,
                Ok(false) => m.missing_includes.push((f.clone(), Arc::from("<command-line>"), 1)),
                Err(err) => {
                    m.err(&err.0);
                    return Err(2);
                }
            }
        }
    }
    if let Some(f) = m.fatal.take() {
        m.err(&f);
        return Err(2);
    }
    let text = m.expand("$(MAKEFLAGS)");
    if text != mflags {
        own_options(&mut m, e, &text);
        let mflags = m.makeflags();
        simple(&mut m, "MFLAGS", build::mflags(&mflags), Origin::File);
        simple(&mut m, "MAKEFLAGS", mflags, Origin::File);
    }
    m.second_expand();
    Ok((m, found_any))
}

/// Try to remake the makefiles. Returns Ok(true) if any changed (restart).
fn remake_makefiles(m: &mut Make, goals: &[String], restarts: u32) -> Result<bool, i32> {
    let mut names: Vec<String> = m.makefiles.clone();
    names.extend(m.missing_includes.iter().map(|(n, _, _)| n.clone()));
    if m.opts.dry_run {
        // One that is a goal as well is only printed, with the goals.
        names.retain(|n| !goals.iter().any(|g| Make::key(g) == Make::key(n)));
    }
    names.dedup();
    if names.is_empty() {
        return Ok(false);
    }
    let mut g = build::Graph::new();
    g.makefile_goals = true;
    m.set_vpath();
    let ids = m.plan_goals(&mut g, &names, true);
    let goal_ids: Vec<usize> = ids
        .into_iter()
        .zip(names.iter())
        .filter_map(|(id, n)| {
            let k = Make::key(n);
            if m.phony.contains(&k) {
                return None;
            }
            // Double-colon rules without prerequisites would loop forever.
            if m.targets.get(&k).is_some_and(|t| t.double_colon && t.rules.iter().all(|r| r.deps.is_empty())) {
                return None;
            }
            id.filter(|&i| g.has_recipe_or_deps(i))
        })
        .collect();
    if goal_ids.is_empty() {
        return Ok(false);
    }
    // As in GNU make, -n, -q and -t don't apply to makefiles (what they
    // print would be out of date), and -B only the first time.
    let (n, q, t, b) = (m.opts.dry_run, m.opts.question, m.opts.touch, m.opts.always_make);
    m.opts.dry_run = false;
    m.opts.question = false;
    m.opts.touch = false;
    m.opts.always_make = b && restarts == 0;
    let (required, optional): (Vec<usize>, Vec<usize>) = goal_ids.iter().partition(|&&i| m.include_at.get(g.key(i)).is_none_or(|at| at.1 > 0));
    g.set_optional(&optional, &required);
    let times = |m: &Make, g: &build::Graph| -> Vec<Option<i128>> { goal_ids.iter().map(|&i| m.mtime(g.file(i))).collect() };
    let before = times(m, &g);
    let js = m.jobserver.clone();
    let (st, ran) = m.execute(&mut g, &goal_ids, true, js);
    m.opts.dry_run = n;
    m.opts.question = q;
    m.opts.touch = t;
    m.opts.always_make = b;
    if st == 130 {
        return Err(130);
    }
    m.considered = g.finished();
    if ran && times(m, &g) != before {
        return Ok(true);
    }
    // The old one won't do.
    if st != 0 {
        if m.opts.keep_going {
            for &i in required.iter().filter(|&&i| g.failed(i)) {
                if let Some((file, line)) = m.include_at.get(g.key(i)) {
                    m.err(&format!("{file}:{line}: Failed to remake makefile '{}'.", g.file(i)));
                }
            }
        }
        return Err(2);
    }
    Ok(false)
}

fn run(e: &Env) -> i32 {
    let mut restarts = 0;
    loop {
        let (mut m, found_any) = match setup(e, restarts) {
            Ok(x) => x,
            Err(st) => return st,
        };
        if restarts < 10 {
            match remake_makefiles(&mut m, &e.cli.goals, restarts) {
                Ok(true) => {
                    restarts += 1;
                    continue;
                }
                Ok(false) => {}
                Err(st) => return st,
            }
        }
        // Required includes that still do not exist.
        for (n, file, line) in m.missing_includes.clone() {
            if line > 0 && !m.exists(&n) {
                let at = if &*file == "<command-line>" { String::new() } else { format!("{file}:{line}: ") };
                m.err(&format!("{at}{n}: No such file or directory"));
                let mut g = build::Graph::new();
                m.plan_goals(&mut g, std::slice::from_ref(&n), false);
                match m.first_missing(&g) {
                    Some(err) => report(&m, &err, true),
                    None => m.err(&format!("*** No rule to make target '{n}'.  Stop.")),
                }
                return 2;
            }
        }
        if m.opts.print_db {
            print_db(&m);
        }
        let goals: Vec<String> = if !e.cli.goals.is_empty() {
            e.cli.goals.clone()
        } else {
            let dg = m.vars.get(".DEFAULT_GOAL").map(|v| v.value.trim().to_string()).filter(|s| !s.is_empty());
            match dg.or_else(|| m.default_goal.clone()) {
                Some(g) => vec![g],
                None => {
                    if found_any {
                        m.err("*** No targets.  Stop.");
                    } else {
                        m.err("*** No targets specified and no makefile found.  Stop.");
                    }
                    return 2;
                }
            }
        };
        // https://xkcd.com/149 (unless the makefile knows how to make one)
        if goals == ["me", "a", "sandwich"]
            && !goals.iter().any(|g| m.targets.contains_key(g) || m.cwd.join(g).exists())
            && !m.targets.contains_key(".DEFAULT")
            && !m.pattern_rules.iter().any(|r| r.targets.iter().any(|t| t == "%"))
        {
            if !e.host.is_admin() {
                m.err("What? Make it yourself.");
                return 2;
            }
            e.host.write_out("\u{1F96A}\n".as_bytes());
            return 0;
        }
        let mut g = build::Graph::new();
        m.set_vpath();
        let ids = m.plan_goals(&mut g, &goals, false);
        let goal_ids: Vec<usize> = ids.iter().flatten().copied().collect();
        let js = m.jobserver.clone();
        let (st, _) = m.execute(&mut g, &goal_ids, false, js);
        if m.clock_skew.load(std::sync::atomic::Ordering::Relaxed) {
            m.err("warning:  Clock skew detected.  Your build may be incomplete.");
        }
        return st;
    }
}

/// Print a planning error: GNU's line (plus "  Stop."), then qmake's
/// extra hint lines.
fn report(m: &Make, err: &str, stop: bool) {
    let (first, rest) = match err.split_once('\n') {
        Some((a, b)) => (a, Some(b)),
        None => (err, None),
    };
    m.err(&format!("{first}{}", if stop { "  Stop." } else { "" }));
    if let Some(r) = rest {
        m.host.write_err(format!("{r}\n").as_bytes());
    }
}

fn print_db(m: &Make) {
    let mut s = String::from("# Make data base (qmake)\n\n# Variables\n\n");
    let mut keys: Vec<&String> = m.vars.keys().filter(|k| !k.starts_with('\u{1}')).collect();
    keys.sort();
    for k in keys {
        let v = &m.vars[k];
        s.push_str(&format!("# {}\n{k} {} {}\n", v.origin.name(), if v.recursive { "=" } else { ":=" }, v.value));
    }
    s.push_str("\n# Implicit Rules\n\n");
    for r in m.all_pattern_rules() {
        s.push_str(&format!("{}:{} {}\n", r.targets.join(" "), if r.terminal { ":" } else { "" }, r.deps.join(" ")));
        for l in r.recipe.iter().flat_map(|r| &r.lines) {
            s.push_str(&format!("\t{l}\n"));
        }
        s.push('\n');
    }
    s.push_str("\n# Files\n\n");
    for k in &m.target_order {
        let t = &m.targets[k];
        for r in &t.rules {
            s.push_str(&format!("{k}:{} {}{}\n", if t.double_colon { ":" } else { "" }, r.deps.join(" "), if r.order_only.is_empty() { String::new() } else { format!(" | {}", r.order_only.join(" ")) }));
            if let Some(rc) = &r.recipe {
                for l in &rc.lines {
                    s.push_str(&format!("\t{l}\n"));
                }
            }
        }
        s.push('\n');
    }
    m.host.write_out(s.as_bytes());
}
