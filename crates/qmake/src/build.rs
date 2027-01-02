//! Dependency graph, implicit rules, the out-of-date decision and the
//! parallel scheduler.

use crate::ar;
use crate::jobserver::{self, JobServer};
use crate::state::*;
use crate::{MakeHost, Ran, RunRequest};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Visiting,
    Planned,
    Done,
}

struct Node {
    name: String,
    key: String,
    file: String,
    deps: Vec<usize>,
    oo: Vec<usize>,
    dep_names: Vec<String>,
    oo_names: Vec<String>,
    recipe: Option<Recipe>,
    /// Extra rules of a double-colon target: (deps, names, recipe).
    dcolon: Vec<(Vec<usize>, Vec<String>, Option<Recipe>)>,
    stem: String,
    scope: Vec<Arc<VarTable>>,
    phony: bool,
    state: St,
    pending: usize,
    parents: Vec<usize>,
    rebuilt: bool,
    failed: bool,
    ran: bool,
    order: usize,
    needed: bool,
    /// The target was found as a plain file with no rule.
    leaf: bool,
    /// Made by an implicit-rule chain and not mentioned in the makefile
    /// (or listed in .INTERMEDIATE / .SECONDARY).
    intermediate: bool,
    /// Intermediate that did not need to be made (yet).
    skipped: bool,
    /// Intermediate that a parent needs: make it.
    forced: bool,
    /// For a skipped intermediate: newest prerequisite time.
    vmtime: Option<i128>,
    /// One rule of a double-colon target (its own node, run in order).
    dc_rule: bool,
    /// For a double-colon rule node: the target's mtime before any of its
    /// rules ran in this make (GNU compares every rule against that).
    dc_mtime: Option<Option<i128>>,
    /// A double-colon target whose rules are `dc_rule` sub-nodes.
    dc_parent: bool,
    /// The other files one run of the recipe makes: a pattern rule with
    /// several targets, or `a b &: c`.
    peers: Vec<String>,
    /// Names the rule, for `&:`.
    group: Option<String>,
    /// What the peers' own rules add: made first, and newer ones count.
    peer_deps: Vec<usize>,
    /// These are finished first, whether they fail or not (`.WAIT`).
    waits: Vec<usize>,
    /// No file and no rule when the graph was planned: the path to it from
    /// the goal. Looked at again when its turn comes, since a recipe that
    /// ran before may have made it.
    missing: Option<Vec<String>>,
    /// Needed only for makefiles that may be missing.
    optional: bool,
    /// For an archive member: the archive.
    archive: Option<String>,
}

impl Node {
    /// Every node that has to be done before this one.
    fn kids(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.deps.iter().chain(&self.peer_deps).chain(&self.oo).chain(self.dcolon.iter().flat_map(|(d, _, _)| d)).copied().collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    fn set_group(&mut self, r: &Rule) {
        if let (false, Some(rc)) = (r.group.is_empty(), &r.recipe) {
            let key = Make::key(&self.name);
            self.peers = r.group.iter().filter(|t| Make::key(t) != key).cloned().collect();
            self.group = Some(format!("{}:{}:{}", rc.file, rc.line, r.group.join(" ")));
        }
    }
}

pub(crate) struct Implicit {
    deps: Vec<String>,
    oo: Vec<String>,
    recipe: Option<Recipe>,
    stem: String,
    pattern: String,
    /// The rule's other targets.
    peers: Vec<String>,
}

pub struct Graph {
    nodes: Vec<Node>,
    index: HashMap<String, usize>,
    /// Keys of every prerequisite named in an explicit rule.
    mentioned: Option<std::collections::HashSet<String>>,
    /// Planning makefiles: goals never use match-anything rules.
    pub makefile_goals: bool,
    /// Keys planned as prerequisites of implicit rules.
    implicit_prereqs: std::collections::HashSet<String>,
    /// The time of each archive before its first member was made.
    archives: HashMap<String, Option<i128>>,
}

impl Graph {
    pub fn new() -> Graph {
        Graph { nodes: Vec::new(), index: HashMap::new(), mentioned: None, makefile_goals: false, implicit_prereqs: Default::default(), archives: HashMap::new() }
    }
}

struct Line {
    text: String,
    silent: bool,
    ignore: bool,
    force: bool,
    /// It has `$(MAKE)` in it.
    makes: bool,
    lineno: usize,
}

struct Job {
    lines: Vec<Line>,
    cwd: std::path::PathBuf,
    env: Arc<Vec<(String, String)>>,
    shell: String,
    flags: String,
    sync: bool,
    dry: bool,
    oneshell: bool,
    target: String,
    file: Arc<str>,
    progress: String,
    /// The recipe shows no commands: `progress` goes before what it says.
    quiet: bool,
    prefix: String,
    colors: bool,
}

struct JobResult {
    status: i32,
    failed_line: usize,
    command: String,
    output: Vec<u8>,
}

enum Ev {
    Done(usize, JobResult),
    Token,
}

impl Job {
    /// `@:`, which says that there is nothing to do: GNU make doesn't run it
    /// either.
    fn nothing(&self, line: &str) -> bool {
        let shell = self.shell.rsplit(['/', '\\']).next().unwrap_or(&self.shell).to_ascii_lowercase();
        line.trim() == ":" && matches!(shell.strip_suffix(".exe").unwrap_or(&shell), "sh" | "bash" | "dash" | "ash" | "ksh" | "zsh" | "qpsh")
    }
}

/// run_job, with a panic in it (a bug in the shell running the recipe)
/// turned into a failed recipe: other jobs go on, as when a recipe's
/// process crashes under GNU make.
fn run_job_contained(host: &dyn MakeHost, job: Job) -> JobResult {
    let Some((at, from)) = host.noting() else { return run_job_caught(host, job) };
    let mut ran = Ran {
        target: job.target.clone(),
        dir: qcore::display_path(&job.cwd),
        commands: job.lines.iter().map(|l| l.text.clone()).collect(),
        from,
        at,
        recursive: job.lines.iter().any(|l| l.makes),
        ..Ran::default()
    };
    let r = run_job_caught(host, job);
    (ran.status, ran.to) = (r.status, host.noting().map_or(from, |n| n.1));
    host.note(ran);
    r
}

fn run_job_caught(host: &dyn MakeHost, job: Job) -> JobResult {
    let (line, command) = job.lines.first().map(|l| (l.lineno, l.text.clone())).unwrap_or_default();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_job(host, job))).unwrap_or_else(|_| JobResult {
        status: 70,
        failed_line: line,
        command,
        output: b"make: internal error while running the recipe (a qpsh bug; please report it)\n".to_vec(),
    })
}

fn run_job(host: &dyn MakeHost, job: Job) -> JobResult {
    let mut out: Vec<u8> = Vec::new();
    let emit = |host: &dyn MakeHost, out: &mut Vec<u8>, s: &[u8], sync: bool| {
        if sync {
            out.extend_from_slice(s);
        } else {
            host.write_out(s);
        }
    };
    let scripts: Vec<(String, bool, bool, bool, usize)> = if job.oneshell && !job.lines.is_empty() {
        let first = &job.lines[0];
        let text = job.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
        vec![(text, first.silent, first.ignore, first.force || job.lines.iter().any(|l| l.force), first.lineno)]
    } else {
        job.lines.iter().map(|l| (l.text.clone(), l.silent, l.ignore, l.force, l.lineno)).collect()
    };
    let first = (job.quiet && !job.dry && !job.progress.is_empty()).then(|| Arc::new(std::sync::Mutex::new(job.progress.clone())));
    for (text, silent, ignore, force, lineno) in scripts {
        if qcore::interrupted() {
            return JobResult { status: 130, failed_line: lineno, command: text, output: out };
        }
        if !silent || job.dry {
            let mut s = String::with_capacity(text.len() + job.progress.len() + 1);
            s.push_str(&job.progress);
            s.push_str(&if job.colors { crate::paint::command(&text) } else { text.clone() });
            s.push('\n');
            emit(host, &mut out, s.as_bytes(), job.sync);
        } else if !text.trim().is_empty() && !job.nothing(&text) {
            host.log(format!("{text}\n").as_bytes());
        }
        if job.dry && !force {
            continue;
        }
        if text.trim().is_empty() || job.nothing(&text) {
            continue;
        }
        let mut cap = Vec::new();
        let st = host.run(RunRequest {
            script: &text,
            cwd: &job.cwd,
            env: &job.env,
            shell: &job.shell,
            shellflags: &job.flags,
            capture: if job.sync { Some(&mut cap) } else { None },
            first: first.as_ref(),
        });
        if let (Some(f), false) = (&first, cap.is_empty()) {
            out.extend_from_slice(std::mem::take(&mut *f.lock().unwrap()).as_bytes());
        }
        out.extend_from_slice(&cap);
        if st != 0 {
            if ignore {
                let m = format!("{}: [{}: {}] Error {} (ignored)\n", job.prefix, loc(&job.file, lineno), job.target, st);
                let m = if job.colors { crate::paint::message(&m) } else { m };
                emit(host, &mut out, m.as_bytes(), job.sync);
                continue;
            }
            return JobResult { status: st, failed_line: lineno, command: text, output: out };
        }
    }
    JobResult { status: 0, failed_line: 0, command: String::new(), output: out }
}

/// First word of a command line, for "not found" hints.
fn command_word(cmd: &str) -> String {
    let mut t = cmd.trim_start();
    // Skip VAR=value prefixes.
    loop {
        let w = t.split_whitespace().next().unwrap_or("");
        if let Some(eq) = w.find('=') {
            if eq > 0 && w[..eq].bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                t = t[w.len()..].trim_start();
                continue;
            }
        }
        break;
    }
    t.split_whitespace().next().unwrap_or("").trim_matches(['"', '\'']).to_string()
}

const FAMILIES: &[(&str, &[&str])] = &[
    ("CC", &["clang", "gcc", "cc", "icx", "cl", "clang-cl", "tcc"]),
    ("CXX", &["clang++", "g++", "c++", "icpx", "icx", "cl", "clang-cl"]),
    ("FC", &["gfortran", "ifx", "ifort", "flang", "flang-new"]),
    ("AR", &["ar", "llvm-ar", "lib"]),
    ("LD", &["ld", "ld.lld", "lld-link", "link"]),
    ("RANLIB", &["ranlib", "llvm-ranlib"]),
    ("PYTHON", &["python3", "python", "py"]),
    ("PKG_CONFIG", &["pkg-config", "pkgconf"]),
    ("AS", &["as", "nasm", "yasm", "ml64", "llvm-as"]),
    ("STRIP", &["strip", "llvm-strip"]),
    ("OBJCOPY", &["objcopy", "llvm-objcopy"]),
    ("WINDRES", &["windres", "llvm-windres", "llvm-rc", "rc"]),
];

/// Locate a program on the recipe PATH.
pub fn which(env: &[(String, String)], name: &str) -> Option<String> {
    let path = env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.as_str()).unwrap_or("");
    let exts = [".exe", ".cmd", ".bat", ".com", ""];
    for d in path.split(';').filter(|d| !d.is_empty()) {
        for e in exts {
            let p = std::path::Path::new(d).join(format!("{name}{e}"));
            if p.is_file() {
                return Some(qcore::display_path(&p));
            }
        }
    }
    None
}

/// What failed so far in a make that goes on after errors without `-k`
/// ([`Make::carry_on`]). GNU make stops at the first one, since a makefile may count on
/// that: `release: test upload` must not upload what failed its tests. Files are
/// another matter: what can be made without the one that failed is no worse for it.
#[derive(Default)]
struct Errors {
    /// The rules whose recipes failed (makefile, line). One rule for several targets
    /// (`$(SUBDIRS): ; $(MAKE) -C $@`) makes things that are alike.
    rules: Vec<(Arc<str>, usize)>,
    /// What failed wasn't only files: then only targets of the same rule are made.
    strict: bool,
    /// So many failed one after the other.
    row: usize,
    /// How many recipes had started at the first one.
    started: usize,
}

/// More errors in a row than this have one reason, which the first of them says best.
const ERRORS_IN_A_ROW: usize = 5;

impl Errors {
    /// Whether the recipe of `n` may still run.
    fn allow(&self, g: &Graph, n: &Node) -> bool {
        let same = n.recipe.as_ref().is_some_and(|r| self.rules.iter().any(|(f, l)| *l == r.line && *f == r.file));
        (same || !self.strict && makes_a_file(g, n)) && !n.waits.iter().any(|&w| g.nodes[w].failed)
    }
}

/// Whether a target is a file that its recipe makes, as far as the makefile tells, and not
/// something to do that nobody put into `.PHONY`: `install: app`.
fn makes_a_file(g: &Graph, n: &Node) -> bool {
    let Some(r) = n.recipe.as_ref().filter(|r| !n.phony && !r.lines.iter().any(|l| calls_make(l))) else { return false };
    let named = |l: &String| {
        ["$@", "$(@", "${@"].iter().any(|v| l.contains(v)) || l.match_indices("-o ").any(|(i, _)| l[i + 3..].trim_start().strip_prefix(n.name.as_str()).is_some_and(|a| a.is_empty() || a.starts_with([' ', '\t'])))
    };
    // (`%.o: %.c ; $(CC) -c $<`)
    let typed = || std::path::Path::new(&n.name).extension().is_some() && n.deps.iter().any(|&d| !g.nodes[d].phony);
    r.lines.iter().any(named) || typed()
}

/// Whether a recipe line starts a sub-make, as written.
fn calls_make(line: &str) -> bool {
    line.contains("$(MAKE)") || line.contains("${MAKE}")
}

/// Whether a recipe line runs even under `-n`.
fn is_recursive(line: &str) -> bool {
    calls_make(line) || line.chars().take_while(|c| matches!(c, '@' | '-' | '+' | ' ' | '\t')).any(|c| c == '+')
}

/// A recipe line without the line breaks (backslash, newline) inside its references: a
/// function would get them in its arguments. Others stay, and show when it is printed.
fn joined_in_refs(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(p) = rest.find('$') {
        out.push_str(&rest[..p]);
        let b = rest.as_bytes();
        let end = match b.get(p + 1) {
            Some(b'(') => crate::expand::find_close(b, p + 2, b'(', b')').map_or(b.len(), |e| e + 1),
            Some(b'{') => crate::expand::find_close(b, p + 2, b'{', b'}').map_or(b.len(), |e| e + 1),
            Some(_) => p + 1 + rest[p + 1..].chars().next().map_or(0, |c| c.len_utf8()),
            None => b.len(),
        };
        let mut inner = &rest[p..end];
        while let Some(k) = inner.find("\\\n") {
            let quoted = inner[..k].bytes().rev().take_while(|c| *c == b'\\').count() % 2 == 1;
            if quoted {
                out.push_str(&inner[..k + 2]);
                inner = &inner[k + 2..];
            } else {
                out.push_str(inner[..k].trim_end_matches([' ', '\t']));
                out.push(' ');
                inner = inner[k + 2..].trim_start_matches([' ', '\t']);
            }
        }
        out.push_str(inner);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// MFLAGS: as options that make itself takes, without the variables.
pub fn mflags(makeflags: &str) -> String {
    let s = makeflags.split(" -- ").next().unwrap_or("");
    match s.strip_prefix(' ') {
        Some(long) => long.to_string(),
        None if s.is_empty() => String::new(),
        None => format!("-{s}"),
    }
}

impl Make {
    // ------------------------------------------------------------ planning

    fn scope_for(&self, name: &str, key: &str, parent: &[Arc<VarTable>]) -> Vec<Arc<VarTable>> {
        let mut s = Vec::new();
        if let Some(t) = self.target_vars.get(key) {
            s.push(t.clone());
        }
        // Pattern-specific: shortest stem first (more specific), never empty.
        let mut pv: Vec<(usize, &Arc<VarTable>)> = self.pattern_vars.iter().filter_map(|(p, t)| pattern_match(p, name).filter(|st| !st.is_empty()).map(|st| (st.len(), t))).collect();
        pv.sort_by_key(|(l, _)| *l);
        s.extend(pv.into_iter().map(|(_, t)| t.clone()));
        if self.any_private {
            let shared = |t: &Arc<VarTable>| if t.values().any(|d| d.private) { Arc::new(t.iter().filter(|(_, d)| !d.private).map(|(k, d)| (k.clone(), d.clone())).collect()) } else { t.clone() };
            s.extend(parent.iter().map(shared));
        } else {
            s.extend(parent.iter().cloned());
        }
        s
    }

    /// The implicit rules in the order they are tried: the makefile's
    /// pattern rules, suffix rules in the order of .SUFFIXES (its own in
    /// place of built-in ones), built-in pattern rules, qpsh's own.
    pub fn all_pattern_rules(&self) -> Vec<PatternRule> {
        // Rules without a recipe only cancel rules with the same targets
        // and prerequisites.
        let mut v: Vec<PatternRule> = self.pattern_rules.iter().filter(|r| r.recipe.is_some()).cloned().collect();
        let taken = |t: &str, d: &str| self.pattern_rules.iter().any(|r| r.targets.len() == 1 && r.deps.len() == 1 && r.targets[0] == t && r.deps[0] == d);
        let mut order: HashMap<String, usize> = HashMap::from([(String::new(), 0)]);
        for s in words(self.suffix_list()) {
            let n = order.len();
            order.entry(s.to_string()).or_insert(n);
        }
        // Two suffixes -> the rule, the makefile's last one first. One that
        // came before its suffixes were declared is among the targets.
        let mut found: HashMap<(usize, usize), (&str, &str, &Recipe)> = HashMap::new();
        let own = self.suffix_rules.iter().rev().filter_map(|(a, b, r)| Some((a.as_str(), b.as_str(), r.as_ref()?)));
        let late = self.targets.iter().filter(|(k, t)| k.starts_with('.') && !t.double_colon && t.rules.len() == 1 && t.rules[0].deps.is_empty()).filter_map(|(k, t)| {
            let at = k[1..].find('.').map(|p| p + 1).unwrap_or(k.len());
            Some((&k[..at], &k[at..], t.rules[0].recipe.as_ref()?))
        });
        let builtin = self.builtin_suffixes.iter().map(|(a, b, r)| (a.as_str(), b.as_str(), r));
        for (a, b, r) in own.chain(late).chain(builtin.filter(|_| !self.opts.no_builtin_rules)) {
            if let (Some(&i), Some(&j)) = (order.get(a), order.get(b)) {
                found.entry((i, j)).or_insert((a, b, r));
            }
        }
        let mut sorted: Vec<_> = found.into_iter().collect();
        sorted.sort_by_key(|(k, _)| *k);
        // `.c.a` is also a rule for the members of archives.
        let members: Vec<PatternRule> = sorted.iter().filter(|(_, (_, b, _))| *b == ".a").map(|(_, (a, _, r))| PatternRule { targets: vec!["(%.o)".into()], deps: vec![format!("%{a}")], order_only: Vec::new(), recipe: Some((*r).clone()), terminal: false, extra: false, again: false }).collect();
        v.extend(members);
        let extra = self.extra_suffixes.iter().filter(|(a, b, _)| !self.opts.no_builtin_rules && order.contains_key(a) && order.contains_key(b)).map(|(a, b, r)| (a.as_str(), b.as_str(), r));
        let pattern = |(a, b, r): (&str, &str, &Recipe), extra: bool| {
            let (t, d) = (format!("%{b}"), format!("%{a}"));
            (!taken(&t, &d)).then(|| PatternRule { targets: vec![t], deps: vec![d], order_only: Vec::new(), recipe: Some(r.clone()), terminal: false, extra, again: false })
        };
        v.extend(sorted.into_iter().filter_map(|(_, r)| pattern(r, false)));
        if !self.opts.no_builtin_rules {
            v.extend(self.builtin_rules.iter().filter(|r| !self.pattern_rules.iter().any(|c| c.targets == r.targets && c.deps == r.deps)).cloned());
        }
        v.extend(extra.filter_map(|r| pattern(r, true)));
        v
    }

    /// Whether an implicit rule can use the prerequisite `name`. Files only
    /// count with their own case, else `x.F` would match rules for `x.f`;
    /// `other_case` is set when one was turned down for that.
    fn ought_to_exist(&self, name: &str, any_case: bool, other_case: &mut bool) -> bool {
        if name == ".WAIT" || name.starts_with("-l") {
            return true;
        }
        if self.targets.contains_key(&Make::key(name)) {
            return true;
        }
        let found = if self.exists(name) { Some(name.to_string()) } else { self.vpath_find(name) };
        match found {
            Some(f) if !any_case && self.other_case(&f) => {
                *other_case = true;
                false
            }
            f => f.is_some(),
        }
    }

    /// Whether the makefile has `name` as a prerequisite, be it of .PHONY.
    fn is_named(&self, name: &str) -> bool {
        let k = Make::key(name);
        [&self.prereqs, &self.phony, &self.precious, &self.intermediate, &self.secondary, &self.kept].iter().any(|s| s.contains(&k))
    }

    /// The implicit rule for `name`. Without one whose files match exactly,
    /// one whose files differ in case will do (makefiles written for Windows).
    /// `scope` has the variables of the target.
    fn find_implicit(&mut self, rules: &[PatternRule], name: &str, depth: u32, scope: &[Arc<VarTable>]) -> Option<Implicit> {
        let mut other_case = false;
        let r = self.search_implicit(rules, name, depth, Some(scope), false, &mut other_case);
        if r.is_none() && other_case {
            return self.search_implicit(rules, name, depth, Some(scope), true, &mut other_case);
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn search_implicit(&mut self, rules: &[PatternRule], name: &str, depth: u32, scope: Option<&[Arc<VarTable>]>, any_case: bool, other_case: &mut bool) -> Option<Implicit> {
        if depth > 4 {
            return None;
        }
        // An archive member: rules for its whole name, then those for `(%.o)`.
        if let Some((archive, _)) = ar::split(name) {
            let inner = &name[archive.len()..];
            return self.search_rules(rules, name, 0, "", depth, scope, any_case, other_case).or_else(|| self.search_rules(rules, inner, 0, archive, depth, scope, any_case, other_case));
        }
        let dir = name.rfind('/').map_or(0, |i| i + 1);
        self.search_rules(rules, name, dir, "", depth, scope, any_case, other_case)
    }

    /// The first `dir` bytes of `name` are its folder; `archive` comes before.
    #[allow(clippy::too_many_arguments)]
    fn search_rules(&mut self, rules: &[PatternRule], name: &str, dir: usize, archive: &str, depth: u32, scope: Option<&[Arc<VarTable>]>, any_case: bool, other_case: &mut bool) -> Option<Implicit> {
        let (dir, base) = name.split_at(dir);
        let member = ar::split(name).is_some();
        // GNU make: a non-terminal match-anything rule never applies to a
        // prerequisite of an implicit rule (depth > 0), nor to a name that
        // another rule's target pattern says is a specific type of file.
        // GNU gives every suffix in .SUFFIXES a dummy rule `%.suf:` for this.
        let specific = std::cell::LazyCell::new(|| {
            words(self.suffix_list()).any(|s| base.len() > s.len() && base.ends_with(s))
                || rules.iter().any(|r| r.targets.iter().any(|t| t != "%" && pattern_match(t, if t.contains('/') { name } else { base }).is_some_and(|s| !s.is_empty())))
        });
        // (stem len, rule idx, stem, dir-prefixed?)
        let mut cands: Vec<(usize, usize, &str, bool)> = Vec::new();
        for (ri, r) in rules.iter().enumerate() {
            for tp in &r.targets {
                if tp == "%" && !r.terminal && (depth > 0 || *specific) {
                    continue;
                }
                // `%: %.o` doesn't link members.
                if tp == "%" && member && r.recipe.as_ref().is_some_and(|r| r.line == 0) {
                    continue;
                }
                let has_slash = tp.contains('/');
                let subject = if has_slash { name } else { base };
                if let Some(stem) = pattern_match(tp, subject) {
                    if stem.is_empty() {
                        continue;
                    }
                    if r.recipe.is_none() && r.deps.is_empty() {
                        continue;
                    }
                    // The folder is part of the stem: `obj/%.o` goes before `%.o`.
                    cands.push((stem.len() + if has_slash { 0 } else { dir.len() }, ri, stem, !has_slash));
                }
            }
        }
        cands.sort_by_key(|c| (c.0, c.1));
        let deps_of = |r: &PatternRule, stem: &str, pre: bool| -> (Vec<String>, Vec<String>) {
            let f = |d: &String| -> String {
                let s = subst_percent(d, stem);
                if pre && !dir.is_empty() && find_percent(d).is_some() { format!("{dir}{s}") } else { s }
            };
            (r.deps.iter().map(f).collect(), r.order_only.iter().map(f).collect())
        };
        // (The third pass is GNU's last resort: a prerequisite that the makefile names
        // somewhere counts as one that is there or can be made. Linux' `%config` needs it.)
        let mut named = false;
        for (extra, pass) in [(false, 0), (false, 1), (true, 0), (true, 1), (false, 2), (true, 2)] {
            if pass == 2 && !named {
                break;
            }
            for (_, ri, stem, pre) in &cands {
                let r = &rules[*ri];
                if r.extra != extra {
                    continue;
                }
                // Not for the built-in rules: C1.C is no C file for c1.o.
                let any_case = any_case && r.recipe.as_ref().is_some_and(|r| r.line > 0);
                let (deps, oo) = if r.again { self.expand_again(r, &format!("{archive}{name}"), if *pre { dir } else { "" }, stem, scope) } else { deps_of(r, stem, *pre) };
                let mut found = Vec::new();
                let ok = deps.iter().chain(&oo).all(|d| {
                    if self.ought_to_exist(d, any_case, other_case) {
                        return true;
                    }
                    if self.is_named(d) {
                        named = true;
                        if pass == 2 {
                            return true;
                        }
                    }
                    if pass == 0 || r.terminal {
                        return false;
                    }
                    let imp = self.search_implicit(rules, d, depth + 1, None, any_case, other_case);
                    let ok = imp.is_some();
                    if self.second_expansion {
                        found.extend(imp.map(|i| (Make::key(d), i)));
                    }
                    ok
                });
                if ok {
                    // Not searched for again: the prerequisites could turn out others.
                    self.found.extend(found);
                    let full_stem = if *pre { format!("{dir}{stem}") } else { stem.to_string() };
                    let mut peers = Vec::new();
                    if r.targets.len() > 1 {
                        let key = Make::key(name);
                        peers.extend(r.targets.iter().map(|t| if *pre { format!("{dir}{}", subst_percent(t, stem)) } else { subst_percent(t, stem) }).filter(|t| Make::key(t) != key).map(|t| format!("{archive}{t}")));
                    }
                    return Some(Implicit { deps, oo, recipe: r.recipe.clone(), stem: full_stem, pattern: r.targets[0].clone(), peers });
                }
            }
        }
        None
    }

    /// `.SECONDEXPANSION` in a pattern rule: its prerequisites for `target`, with `$@`,
    /// `$*` and the variables of the target. `dir` is the folder that the pattern left out.
    fn expand_again(&mut self, r: &PatternRule, target: &str, dir: &str, stem: &str, scope: Option<&[Arc<VarTable>]>) -> (Vec<String>, Vec<String>) {
        let key = Make::key(target);
        let scope = scope.map_or_else(|| self.scope_for(target, &key, &[]), |s| s.to_vec());
        // What other rules say it needs.
        let (deps, order_only) = self.targets.get(&key).and_then(|t| t.rules.first()).map(|r| (r.deps.clone(), r.order_only.clone())).unwrap_or_default();
        let auto = Auto { target: target.to_string(), newer: Vec::new(), deps, order_only, stem: format!("{dir}{stem}") };
        let saved = (self.auto.replace(Arc::new(auto)), std::mem::replace(&mut self.scope, scope));
        let (mut deps, mut order_only) = (Vec::new(), Vec::new());
        let mut bar = false;
        for (i, w) in r.deps.iter().chain(&r.order_only).enumerate() {
            bar |= i >= r.deps.len();
            // The first % of a word is the stem, and then the folder comes before all
            // that the word turns into.
            let (text, dir) = match w.find('%') {
                Some(p) if dir.is_empty() => (format!("{}$*{}", &w[..p], &w[p + 1..]), ""),
                Some(p) => (format!("{}$(*F){}", &w[..p], &w[p + 1..]), dir),
                None => (w.clone(), ""),
            };
            for (n, part) in self.expand(&text).split('|').enumerate() {
                bar |= n > 0;
                let names = self.split_words_glob(part).into_iter().map(|d| if dir.is_empty() { d } else { format!("{dir}{d}") });
                if bar { order_only.extend(names) } else { deps.extend(names) }
            }
        }
        (self.auto, self.scope) = saved;
        (deps, order_only)
    }

    fn new_node(&self, g: &mut Graph, name: &str, key: String) -> usize {
        let id = g.nodes.len();
        g.nodes.push(Node {
            name: name.to_string(),
            key: key.clone(),
            file: name.to_string(),
            deps: Vec::new(),
            oo: Vec::new(),
            dep_names: Vec::new(),
            oo_names: Vec::new(),
            recipe: None,
            dcolon: Vec::new(),
            stem: String::new(),
            scope: Vec::new(),
            phony: self.phony.contains(&key),
            state: St::Visiting,
            pending: 0,
            parents: Vec::new(),
            rebuilt: false,
            failed: false,
            ran: false,
            order: 0,
            needed: false,
            leaf: false,
            intermediate: self.intermediate.contains(&key) || self.secondary.contains(&key),
            skipped: false,
            forced: false,
            vmtime: None,
            dc_rule: false,
            dc_mtime: None,
            dc_parent: false,
            peers: Vec::new(),
            group: None,
            peer_deps: Vec::new(),
            waits: Vec::new(),
            missing: None,
            optional: false,
            archive: ar::split(name).map(|(a, _)| Make::file_key(a)),
        });
        g.index.insert(key, id);
        id
    }

    /// Build the graph for `name`. `chain` is the path from the goal, for
    /// error messages. Returns None if the target has no rule and no file
    /// (error recorded) or is part of a cycle.
    fn plan(&mut self, g: &mut Graph, rules: &[PatternRule], name: &str, parent: Option<usize>, chain: &mut Vec<String>, soft: bool) -> Option<usize> {
        let key = Make::key(name);
        if let Some(&id) = g.index.get(&key) {
            if g.nodes[id].state == St::Visiting {
                let p = parent.map(|p| g.nodes[p].name.clone()).unwrap_or_default();
                self.err(&format!("Circular {p} <- {name} dependency dropped."));
                return None;
            }
            if let Some(p) = parent {
                g.nodes[id].parents.push(p);
            }
            return Some(id);
        }
        // Found by directory search and also known by its full name: one
        // file, which stays where it is when it's remade.
        if !self.targets.contains_key(&key) && !self.exists(name) {
            if let Some(found) = self.vpath_find(name) {
                let k = Make::key(&found);
                if g.index.contains_key(&k) || self.targets.contains_key(&k) || g.mentioned.as_ref().is_some_and(|m| m.contains(&k)) {
                    let id = self.plan(g, rules, &found, parent, chain, soft);
                    if let Some(id) = id {
                        g.index.insert(key, id);
                    }
                    return id;
                }
            }
        }
        let id = self.new_node(g, name, key.clone());
        if let Some(p) = parent {
            g.nodes[id].parents.push(p);
        }
        if name.starts_with("-l") && !self.targets.contains_key(&key) && !self.exists(name) {
            // A library: the file, or else what it is called, for the linker to find.
            // (GNU make fails then: it only knows /lib and /usr/lib.)
            let n = &mut g.nodes[id];
            n.leaf = true;
            n.state = St::Planned;
            match self.library(&name[2..]) {
                Some(f) => n.file = f,
                None => (n.skipped, n.vmtime) = (true, Some(i128::MIN)),
            }
            return Some(id);
        }
        let parent_scope = parent.map(|p| g.nodes[p].scope.clone()).unwrap_or_default();
        g.nodes[id].scope = self.scope_for(name, &key, &parent_scope);
        let phony = g.nodes[id].phony;
        // Makefiles and prerequisites of implicit rules are never made through
        // match-anything rules.
        let imp = match self.targets.get(&key) {
            _ if phony => None,
            Some(t) if t.double_colon || t.rules[0].recipe.is_some() => None,
            t => {
                let start = u32::from((t.is_none() && parent.is_none() && g.makefile_goals) || g.implicit_prereqs.contains(&key));
                match self.found.remove(&key) {
                    Some(i) => Some(i),
                    None => self.find_implicit(rules, name, start, &g.nodes[id].scope),
                }
            }
        };
        let target = self.targets.get(&key);
        let mut deps: Vec<String> = Vec::new();
        let mut oo: Vec<String> = Vec::new();
        let mut recipe: Option<Recipe> = None;
        let mut stem = String::new();
        let mut dcolon_rules: Vec<Rule> = Vec::new();
        // How many leading entries of `deps` an implicit rule supplied.
        let mut n_imp = 0usize;
        match target {
            Some(t) if t.double_colon && t.rules.len() > 1 => {
                // Each rule becomes its own node, made in order.
                dcolon_rules.extend(t.rules.iter().cloned());
                g.nodes[id].dc_parent = true;
            }
            Some(t) if t.double_colon => {
                for (i, r) in t.rules.iter().enumerate() {
                    if i == 0 {
                        deps = r.deps.clone();
                        oo = r.order_only.clone();
                        recipe = r.recipe.clone();
                        g.nodes[id].set_group(r);
                    } else {
                        dcolon_rules.push(r.clone());
                    }
                }
            }
            Some(t) => {
                let r = &t.rules[0];
                deps = r.deps.clone();
                oo = r.order_only.clone();
                recipe = r.recipe.clone();
                stem = r.stem.clone().unwrap_or_default();
                g.nodes[id].set_group(r);
                if recipe.is_none() && !phony {
                    if let Some(imp) = imp {
                        n_imp = imp.deps.len();
                        let mut d = imp.deps;
                        d.extend(deps);
                        deps = d;
                        oo.extend(imp.oo);
                        recipe = imp.recipe;
                        stem = imp.stem;
                        g.nodes[id].peers = imp.peers;
                        let _ = imp.pattern;
                    } else if !self.exists(name) {
                        // Directory search applies to named targets too.
                        if let Some(found) = self.vpath_find(name) {
                            g.nodes[id].file = found;
                        } else if let Some(def) = self.targets.get(".DEFAULT").and_then(|t| t.rules[0].recipe.clone()) {
                            recipe = Some(def);
                        }
                    }
                }
            }
            None => {
                match imp {
                    Some(imp) => {
                        n_imp = imp.deps.len();
                        deps = imp.deps;
                        oo = imp.oo;
                        recipe = imp.recipe;
                        stem = imp.stem;
                        g.nodes[id].peers = imp.peers;
                    }
                    None => {
                        if self.exists(name) {
                            g.nodes[id].leaf = true;
                        } else if let Some(found) = self.vpath_find(name) {
                            g.nodes[id].leaf = true;
                            g.nodes[id].file = found;
                        } else if let Some(def) = self.targets.get(".DEFAULT").and_then(|t| t.rules[0].recipe.clone()) {
                            recipe = Some(def);
                        } else if !phony {
                            if !soft {
                                g.nodes[id].missing = Some(chain.clone());
                            }
                            g.nodes[id].state = St::Planned;
                            return Some(id);
                        }
                    }
                }
            }
        }
        // GNU: directory search applies to every target, ruled or not. A
        // target found that way is used as found while it is up to date.
        if g.nodes[id].file == name && !self.exists(name) {
            if let Some(found) = self.vpath_find(name) {
                g.nodes[id].file = found;
            }
        }
        g.nodes[id].recipe = recipe;
        g.nodes[id].stem = stem;
        chain.push(name.to_string());
        let mut resolve_deps = |m: &mut Make, g: &mut Graph, list: &[String], n_imp: usize, id: usize| -> (Vec<usize>, Vec<String>) {
            let mut ids = Vec::new();
            let mut names = Vec::new();
            // How many there were before each `.WAIT`.
            let mut waits = Vec::new();
            for (i, d) in list.iter().enumerate() {
                if d.is_empty() {
                    continue;
                }
                if d == ".WAIT" {
                    waits.push(ids.len());
                    continue;
                }
                if i < n_imp {
                    g.implicit_prereqs.insert(Make::key(d));
                }
                match m.plan(g, rules, d, Some(id), chain, false) {
                    Some(did) => {
                        if i < n_imp {
                            let dn = &g.nodes[did];
                            let mentioned = g.mentioned.as_ref().is_some_and(|s| s.contains(&dn.key));
                            let mentioned = mentioned || m.is_kept(&dn.key);
                            if !mentioned && !dn.leaf && !dn.phony && dn.recipe.is_some() && !m.targets.contains_key(&dn.key) && m.mtime(&dn.file).is_none() {
                                g.nodes[did].intermediate = true;
                            }
                        }
                        ids.push(did);
                        names.push(g.nodes[did].file.clone());
                    }
                    None => {
                        if let Some(&did) = g.index.get(&Make::key(d)) {
                            // Failed (no rule): still a dependency, so the parent fails.
                            if g.nodes[did].failed {
                                ids.push(did);
                            }
                        }
                        names.push(d.clone());
                    }
                }
            }
            for at in waits {
                g.wait(&ids[..at], &ids[at..]);
            }
            (ids, names)
        };
        let (mut dids, mut dnames) = resolve_deps(self, g, &deps, n_imp, id);
        let (mut oids, onames) = resolve_deps(self, g, &oo, 0, id);
        let mut peer_deps = Vec::new();
        if !g.nodes[id].peers.is_empty() {
            let peers = g.nodes[id].peers.clone();
            let ours = |d: &str| Make::key(d) == key || peers.iter().any(|p| Make::key(p) == Make::key(d));
            for p in &peers {
                if let Some(t) = self.targets.get(&Make::key(p)).filter(|t| !t.double_colon) {
                    let more: Vec<String> = t.rules[0].deps.iter().filter(|d| !ours(d) && !deps.contains(d)).cloned().collect();
                    peer_deps.extend(resolve_deps(self, g, &more, 0, id).0);
                }
            }
        }
        if self.any_extra {
            let mut more = self.extra_prereqs(name, &key, &g.nodes[id].scope);
            let order_only = more.split_off(more.iter().position(|d| d == "|").unwrap_or(more.len()));
            peer_deps.extend(resolve_deps(self, g, &more, 0, id).0);
            oids.extend(resolve_deps(self, g, order_only.get(1..).unwrap_or_default(), 0, id).0);
        }
        g.nodes[id].peer_deps = peer_deps;
        let mut dc = Vec::new();
        if g.nodes[id].dc_parent {
            let mut prev: Option<usize> = None;
            let t0 = if phony { None } else { self.mtime(&g.nodes[id].file) };
            for (i, r) in dcolon_rules.into_iter().enumerate() {
                let sid = self.new_node(g, name, format!("{key}\u{1}{i}"));
                let (file, scope) = (g.nodes[id].file.clone(), g.nodes[id].scope.clone());
                let sn = &mut g.nodes[sid];
                sn.file = file;
                sn.scope = scope;
                sn.phony = phony;
                sn.dc_rule = true;
                sn.dc_mtime = Some(t0);
                sn.recipe = r.recipe.clone();
                sn.stem = r.stem.clone().unwrap_or_default();
                sn.set_group(&r);
                sn.parents.push(id);
                let (ids, names) = resolve_deps(self, g, &r.deps, 0, sid);
                let sn = &mut g.nodes[sid];
                sn.deps = ids;
                sn.dep_names = names;
                if let Some(p) = prev {
                    sn.oo = vec![p];
                }
                sn.state = St::Planned;
                prev = Some(sid);
                dids.push(sid);
                dnames.push(name.to_string());
            }
        } else {
            for r in dcolon_rules {
                let (ids, names) = resolve_deps(self, g, &r.deps, 0, id);
                dc.push((ids, names, r.recipe.clone()));
            }
        }
        chain.pop();
        let n = &mut g.nodes[id];
        n.deps = dids;
        n.dep_names = dnames;
        n.oo = oids;
        n.oo_names = onames;
        n.dcolon = dc;
        n.state = St::Planned;
        Some(id)
    }

    /// The error for a file that isn't there and that no rule makes.
    fn missing_error(&self, name: &str, chain: &[String]) -> String {
        let Some(p) = chain.last() else {
            return format!("*** No rule to make target '{name}'.{}", self.missing_hint(name));
        };
        let mut m = format!("*** No rule to make target '{name}', needed by '{p}'.");
        if chain.len() > 1 && self.hints_on() {
            m.push_str(&format!("\n{}:   dependency chain: {} -> {name}", self.prefix(), chain.join(" -> ")));
        }
        m.push_str(&self.missing_hint(name));
        m
    }

    /// The first file in the graph that is still missing, as an error.
    pub fn first_missing(&self, g: &Graph) -> Option<String> {
        g.nodes.iter().find_map(|n| n.missing.as_ref().filter(|_| !self.exists(&n.name)).map(|c| self.missing_error(&n.name, c)))
    }

    /// Look for a missing file again. True if it's there now, or if a rule
    /// can make it, which is then added to the running graph.
    fn retry_missing(&mut self, g: &mut Graph, id: usize, ready: &mut BTreeSet<(usize, usize)>) -> bool {
        self.forget_all_mtimes();
        let name = g.nodes[id].name.clone();
        let key = g.nodes[id].key.clone();
        if let Some(f) = self.exists(&name).then(|| name.clone()).or_else(|| self.vpath_find(&name)) {
            let n = &mut g.nodes[id];
            n.file = f;
            n.leaf = true;
            n.missing = None;
            ready.insert((n.order, id));
            return true;
        }
        let rules = self.all_pattern_rules();
        let start = if g.implicit_prereqs.contains(&key) { 1 } else { 0 };
        if self.find_implicit(&rules, &name, start, &g.nodes[id].scope).is_none() {
            return false;
        }
        // Plan it again as a new node, and move the result to this one.
        let mut chain = g.nodes[id].missing.take().unwrap_or_default();
        let parent = g.nodes[id].parents.first().copied();
        let (old_parents, order) = (g.nodes[id].parents.clone(), g.nodes[id].order);
        g.index.remove(&key);
        let new = self.plan(g, &rules, &name, parent, &mut chain, false).unwrap_or(g.nodes.len() - 1);
        g.nodes.swap(id, new);
        g.index.insert(key, id);
        g.nodes[id].parents = old_parents;
        g.nodes[id].order = order;
        g.nodes[id].needed = true;
        for n in &mut g.nodes {
            n.parents.retain(|&p| p != new);
        }
        for k in std::iter::once(id).chain(new + 1..g.nodes.len()) {
            g.nodes[k].order = order;
            g.nodes[k].needed = true;
            let kids = g.nodes[k].kids();
            g.nodes[k].pending = kids.iter().filter(|&&d| g.nodes[d].state != St::Done).count();
            for d in kids {
                if !g.nodes[d].parents.contains(&k) {
                    g.nodes[d].parents.push(k);
                }
            }
            if g.nodes[k].pending == 0 {
                ready.insert((order, k));
            }
        }
        true
    }

    /// Hint for a missing source file: similar names nearby.
    fn missing_hint(&self, name: &str) -> String {
        if !self.hints_on() {
            return String::new();
        }
        let p = self.resolve_path(name);
        let Some(dir) = p.parent().filter(|_| ar::split(name).is_none()) else { return String::new() };
        let base = p.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if !dir.is_dir() {
            return format!("\n{}:   (directory '{}' does not exist)", self.prefix(), qcore::display_path(dir));
        }
        let stem = base.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or(base.clone());
        let mut similar: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                let l = n.to_ascii_lowercase();
                if l == base || (l.starts_with(&stem) && l.len() <= stem.len() + 6 && !stem.is_empty()) {
                    similar.push(n);
                }
            }
        }
        similar.sort();
        similar.truncate(5);
        if similar.is_empty() { String::new() } else { format!("\n{}:   similar files: {}", self.prefix(), similar.join(", ")) }
    }

    // ------------------------------------------------------------ deciding

    fn dep_newer(&self, g: &Graph, d: usize, t: Option<i128>) -> bool {
        let dn = &g.nodes[d];
        // `make -n` only printed the recipe: act as if it had made the file.
        // Sub-makes ran for real.
        let printed = |r: &Recipe| r.lines.iter().any(|l| !is_recursive(l));
        if dn.phony || self.opts.dry_run && dn.ran && (dn.recipe.iter().any(printed) || dn.dcolon.iter().any(|(_, _, r)| r.iter().any(printed))) {
            return true;
        }
        let dm = self.mtime(&dn.file);
        match (dm, t) {
            (None, _) => dn.rebuilt || dn.ran || self.considered.contains(&dn.key),
            (Some(_), None) => true,
            (Some(a), Some(b)) => a > b,
        }
    }

    /// Does `id` need its recipe run? Returns (needed, newer deps).
    fn out_of_date(&self, g: &Graph, id: usize, deps: &[usize]) -> (bool, Vec<String>) {
        let n = &g.nodes[id];
        let t = match n.dc_mtime {
            _ if n.phony => None,
            Some(t0) => t0,
            // A group is as old as its oldest file. (Not so for a pattern
            // rule's targets, as in GNU make.)
            None if n.group.is_some() => n.peers.iter().chain([&n.file]).map(|f| self.target_time(f)).min().flatten(),
            None => self.time_before(g, n, deps).unwrap_or_else(|| self.target_time(&n.file)),
        };
        let mut newer = Vec::new();
        for &d in deps {
            if self.dep_newer(g, d, t) {
                newer.push(g.nodes[d].file.clone());
            }
        }
        let need = n.phony || t.is_none() || !newer.is_empty() || self.opts.always_make || n.peer_deps.iter().any(|&d| self.dep_newer(g, d, t));
        if self.opts.always_make {
            newer = deps.iter().map(|&d| g.nodes[d].file.clone()).collect();
        }
        (need, newer)
    }

    /// For `lib.a: lib.a(x.o)`: the archive's time before a recipe put
    /// `x.o` in it, or `ranlib lib.a` would never be needed.
    fn time_before(&self, g: &Graph, n: &Node, deps: &[usize]) -> Option<Option<i128>> {
        if g.archives.is_empty() {
            return None;
        }
        let key = Make::file_key(&n.file);
        let t = g.archives.get(&key)?;
        deps.iter().any(|&d| g.nodes[d].archive.as_ref() == Some(&key)).then_some(*t)
    }

    /// Estimate how many recipes will run (for progress), bottom-up.
    fn estimate(&self, g: &Graph, order: &[usize]) -> usize {
        let mut will: Vec<bool> = vec![false; g.nodes.len()];
        // Files that a recipe counted before makes as well.
        let mut made: std::collections::HashSet<String> = Default::default();
        let mut count = 0;
        for &id in order {
            let n = &g.nodes[id];
            if n.leaf || n.failed || self.considered.contains(&n.key) {
                continue;
            }
            let t = if n.phony { None } else { self.target_time(&n.file) };
            let mut need = n.phony || t.is_none() || self.opts.always_make;
            if !need {
                for &d in &n.deps {
                    if will[d] || g.nodes[d].phony {
                        need = true;
                        break;
                    }
                    if let (Some(a), Some(b)) = (self.mtime(&g.nodes[d].file), t) {
                        if a > b {
                            need = true;
                            break;
                        }
                    }
                }
            }
            will[id] = need;
            if need && n.recipe.is_some() && !made.contains(&n.key) {
                count += 1;
                made.extend(n.peers.iter().map(|p| Make::key(p)));
            }
            count += n.dcolon.iter().filter(|(_, _, r)| r.is_some()).count() * (need as usize);
        }
        count
    }

    // ------------------------------------------------------------ recipes

    fn recipe_lines(&mut self, g: &Graph, id: usize, recipe: &Recipe, deps: &[usize], dep_names: &[String], newer: Vec<String>) -> Vec<Line> {
        let n = &g.nodes[id];
        let _ = deps;
        let auto = Auto {
            target: n.name.clone(),
            deps: dep_names.to_vec(),
            newer,
            order_only: n.oo_names.clone(),
            stem: if n.stem.is_empty() { infer_stem(ar::member(&n.name), self.suffix_list()) } else { n.stem.clone() },
        };
        self.auto = Some(Arc::new(auto));
        self.scope = n.scope.clone();
        let silent_all = self.opts.silent || self.all_silent || self.silent_targets.contains(&n.key);
        let ignore_all = self.opts.ignore_errors || self.all_ignore || self.ignore_targets.contains(&n.key);
        let mut out = Vec::new();
        let pos = self.pos.clone();
        for (i, raw) in recipe.lines.iter().enumerate() {
            if self.fatal.is_some() {
                break;
            }
            self.pos = (recipe.file.clone(), recipe.line + i);
            let makes = calls_make(raw);
            // The prefixes of a line count for all that it expands to.
            let marks = &raw[..raw.len() - raw.trim_start_matches(['@', '-', '+', ' ', '\t']).len()];
            let (silent_all, ignore_all, is_sub) = (silent_all || marks.contains('@'), ignore_all || marks.contains('-'), makes || marks.contains('+'));
            let text = if raw.contains("\\\n") { self.expand(&joined_in_refs(raw)) } else { self.expand(raw) };
            // A line may expand to several (canned recipes with newlines).
            for piece in split_recipe_lines(&text) {
                let mut s = piece.as_str();
                let (mut silent, mut ignore, mut force) = (silent_all, ignore_all, is_sub);
                loop {
                    let t = s.trim_start_matches([' ', '\t']);
                    match t.chars().next() {
                        Some('@') => silent = true,
                        Some('-') => ignore = true,
                        Some('+') => force = true,
                        _ => {
                            s = t;
                            break;
                        }
                    }
                    s = &t[1..];
                }
                if s.trim().is_empty() {
                    continue;
                }
                out.push(Line { text: s.to_string(), silent, ignore, force, makes, lineno: recipe.line + i });
            }
        }
        self.pos = pos;
        self.auto = None;
        self.scope.clear();
        out
    }

    fn suffix_list(&self) -> &str {
        self.vars.get(".SUFFIXES").map_or("", |v| &v.value)
    }

    /// Environment for recipes: process env + exported variables.
    pub fn recipe_env(&mut self) -> Vec<(String, String)> {
        let mut map: Vec<(String, String)> = Vec::with_capacity(self.env.len() + 8);
        let mut idx: HashMap<String, usize> = HashMap::new();
        for (k, v) in &self.env {
            // (`undefine` takes it from commands as well.)
            if !self.vars.contains_key(k) && valid_env_name(k) {
                continue;
            }
            let ku = k.to_ascii_uppercase();
            match idx.get(&ku) {
                Some(&i) => map[i] = (k.clone(), v.clone()),
                None => {
                    idx.insert(ku, map.len());
                    map.push((k.clone(), v.clone()));
                }
            }
        }
        let names: Vec<(String, Option<bool>, Origin)> = self.vars.iter().map(|(k, v)| (k.clone(), v.export, v.origin)).collect();
        let scoped: Vec<(String, Option<bool>)> = self.scope.iter().flat_map(|t| t.iter().map(|(k, v)| (k.clone(), v.export))).collect();
        let set = |map: &mut Vec<(String, String)>, idx: &mut HashMap<String, usize>, k: &str, v: String| {
            let ku = k.to_ascii_uppercase();
            match idx.get(&ku) {
                Some(&i) => map[i] = (k.to_string(), v),
                None => {
                    idx.insert(ku, map.len());
                    map.push((k.to_string(), v));
                }
            }
        };
        for (k, exp, origin) in names.iter().map(|(k, e, o)| (k.as_str(), *e, *o)).chain(scoped.iter().map(|(k, e)| (k.as_str(), *e, Origin::File))) {
            if !valid_env_name(k) || matches!(k, "MAKEFLAGS" | "MAKELEVEL" | "MFLAGS" | "SHELL" | "MAKEFILE_LIST" | ".SHELLFLAGS") {
                continue;
            }
            let export = match exp {
                Some(e) => e,
                None => self.export_all || matches!(origin, Origin::Environment | Origin::EnvOverride | Origin::CommandLine),
            };
            if export {
                // (What the environment has goes on as it is, `$` and all: it is in the map.)
                if matches!(origin, Origin::Environment | Origin::EnvOverride) {
                    continue;
                }
                let v = self.var(k);
                set(&mut map, &mut idx, k, v);
            } else if exp == Some(false) {
                if let Some(i) = idx.remove(&k.to_ascii_uppercase()) {
                    map[i].0.clear();
                }
            }
        }
        map.retain(|(k, _)| !k.is_empty());
        let mf = self.makeflags();
        set(&mut map, &mut idx, "MFLAGS", mflags(&mf));
        set(&mut map, &mut idx, "MAKEFLAGS", mf);
        set(&mut map, &mut idx, "MAKELEVEL", (self.level + 1).to_string());
        // (A make in a recipe may write to no terminal: with --log, or `| tee`.)
        if self.carry_on || self.opts.stop {
            set(&mut map, &mut idx, "QMAKE_KEEP_GOING", if self.carry_on { "1" } else { "0" }.to_string());
        }
        map
    }

    /// Without one-letter options it starts with a space, so that a makefile finds none
    /// in `$(firstword -$(MAKEFLAGS))`.
    pub fn makeflags(&self) -> String {
        let mut letters = String::new();
        if self.opts.keep_going {
            letters.push('k');
        }
        if self.opts.dry_run {
            letters.push('n');
        }
        if self.opts.silent {
            letters.push('s');
        }
        if self.opts.ignore_errors {
            letters.push('i');
        }
        if self.opts.always_make {
            letters.push('B');
        }
        if self.opts.env_override {
            letters.push('e');
        }
        if self.opts.no_builtin_rules {
            letters.push('r');
        }
        if self.opts.no_builtin_vars {
            letters.push('R');
        }
        if self.opts.print_dir == Some(true) {
            letters.push('w');
        }
        if self.opts.question {
            letters.push('q');
        }
        if self.opts.touch {
            letters.push('t');
        }
        let mut s = String::new();
        if !letters.is_empty() {
            s.push_str(&letters);
        }
        if self.opts.jobs > 1 {
            s.push_str(&format!(" -j{}", self.opts.jobs));
        }
        if let Some(js) = self.vars.get("\u{1}jobserver") {
            s.push_str(&format!(" --jobserver-auth={}", js.value));
        }
        if self.opts.output_sync {
            s.push_str(" -Otarget");
        }
        if self.opts.print_dir == Some(false) {
            s.push_str(" --no-print-directory");
        }
        if self.opts.warn_undefined {
            s.push_str(" --warn-undefined-variables");
        }
        for d in &self.opts.include_dirs {
            s.push_str(&format!(" -I{}", d.replace('\\', "/").replace(' ', "\\ ")));
        }
        let mut overrides: Vec<String> = self
            .vars
            .iter()
            .filter(|(_, v)| v.origin == Origin::CommandLine)
            .map(|(k, v)| format!("{}={}", k, v.value.replace('\\', "\\\\").replace(' ', "\\ ")))
            .collect();
        overrides.sort();
        if !overrides.is_empty() {
            s.push_str(" -- ");
            s.push_str(&overrides.join(" "));
        }
        s
    }

    // ------------------------------------------------------------ running

    pub fn plan_goals(&mut self, g: &mut Graph, goals: &[String], soft: bool) -> Vec<Option<usize>> {
        if g.mentioned.is_none() {
            let mut s = std::collections::HashSet::new();
            for t in self.targets.values() {
                for r in &t.rules {
                    for d in r.deps.iter().chain(r.order_only.iter()) {
                        s.insert(Make::key(d));
                    }
                }
            }
            self.prereqs.clone_from(&s);
            for d in self.pattern_rules.iter().flat_map(|r| r.deps.iter().chain(&r.order_only)) {
                if find_percent(d).is_none() {
                    s.insert(Make::key(d));
                }
            }
            g.mentioned = Some(s);
        }
        if let Some(m) = &mut g.mentioned {
            m.extend(goals.iter().map(|goal| Make::key(goal)));
        }
        self.found.clear();
        let rules = self.all_pattern_rules();
        let mut out = Vec::new();
        for goal in goals {
            let mut chain = Vec::new();
            out.push(self.plan(g, &rules, goal, None, &mut chain, soft));
        }
        out
    }

    /// Run the graph for `goals`. Returns (status, whether any recipe ran
    /// for the goal nodes themselves).
    pub fn execute(&mut self, g: &mut Graph, goals: &[usize], quiet_goals: bool, js: Option<Arc<JobServer>>) -> (i32, bool) {
        // Post-order numbering and the needed set.
        let mut order: Vec<usize> = Vec::new();
        let mut seen = vec![false; g.nodes.len()];
        fn dfs(g: &Graph, id: usize, seen: &mut Vec<bool>, order: &mut Vec<usize>) {
            if seen[id] {
                return;
            }
            seen[id] = true;
            let n = &g.nodes[id];
            for &k in n.deps.iter().chain(&n.peer_deps).chain(&n.oo).chain(n.dcolon.iter().flat_map(|(d, _, _)| d)) {
                dfs(g, k, seen, order);
            }
            order.push(id);
        }
        for &gid in goals {
            dfs(g, gid, &mut seen, &mut order);
        }
        for (i, &id) in order.iter().enumerate() {
            g.nodes[id].order = i;
            g.nodes[id].needed = true;
        }
        let mut ready: BTreeSet<(usize, usize)> = BTreeSet::new();
        for &id in &order {
            let n = &g.nodes[id];
            if n.state == St::Done {
                continue;
            }
            let pending = n.kids().iter().filter(|&&k| g.nodes[k].state != St::Done).count();
            g.nodes[id].pending = pending;
            if pending == 0 {
                ready.insert((g.nodes[id].order, id));
            }
        }
        // Parents lists may contain duplicates or non-needed nodes; rebuild.
        for id in 0..g.nodes.len() {
            g.nodes[id].parents.clear();
        }
        for &id in &order {
            for k in g.nodes[id].kids() {
                g.nodes[k].parents.push(id);
            }
        }

        let progress = self.progress_on() && !quiet_goals;
        let mut total = if progress { self.estimate(g, &order) } else { 0 };
        let mut started = 0usize;
        let t0 = Instant::now();
        let limit = if self.not_parallel { 1 } else { self.opts.jobs.max(1) };
        let (tx, rx) = mpsc::channel::<Ev>();
        let mut running = 0usize;
        let mut held = 0usize;
        let mut token_req: Option<Arc<AtomicBool>> = None;
        let mut stop = false;
        let mut status = 0;
        let mut any_goal_ran = false;
        let mut failed_targets: Vec<String> = Vec::new();
        let mut max_par = 0usize;
        let mut interrupted = false;
        let sync = self.opts.output_sync;
        let shell = self.var("SHELL");
        let flags = {
            let f = self.var(".SHELLFLAGS");
            if f.is_empty() { "-c".to_string() } else { f }
        };
        let env_global = Arc::new(self.recipe_env());
        let prefix = self.prefix();
        let color = progress && self.colors;
        let mut taskbar_last = u32::MAX;
        // Started recipes that make several files: each file (and each `&:`
        // rule) -> the node running it, and the nodes waiting for that one.
        let mut making: HashMap<String, usize> = HashMap::new();
        let mut waiting: HashMap<usize, Vec<usize>> = HashMap::new();
        // The nodes whose recipes are running.
        let mut busy: Vec<usize> = Vec::new();

        // Goals: which ones are told about, and what ran for them.
        let mut told = vec![quiet_goals || self.opts.silent || self.opts.question; goals.len()];
        let mut counted = Default::default();
        // Missing makefiles whose `include` line was shown.
        let mut shown: Vec<usize> = Vec::new();
        let mut errors: Option<Errors> = None;
        let may_carry_on = self.carry_on && !self.opts.keep_going && !self.opts.stop && !self.not_parallel && !quiet_goals;

        loop {
            if qcore::interrupted() && !interrupted {
                interrupted = true;
                stop = true;
            }
            // Dispatch.
            while !stop {
                self.tell_goals(g, goals, &mut told, &mut counted, running > 0);
                // A missing file waits for what comes before it. Two `ar`
                // at once would spoil their archive.
                let blocked = |o: usize, id: usize| {
                    let n = &g.nodes[id];
                    n.missing.is_some() && busy.iter().any(|&r| g.nodes[r].order < o)
                        || n.archive.is_some() && busy.iter().any(|&r| g.nodes[r].archive == n.archive)
                        || n.waits.iter().any(|&w| g.nodes[w].needed && g.nodes[w].state != St::Done)
                };
                let next = ready.iter().find(|&&(o, id)| !blocked(o, id)).or_else(|| ready.first().filter(|_| running == 0));
                let Some(&(o, id)) = next else { break };
                if g.nodes[id].missing.is_some() {
                    ready.remove(&(o, id));
                    if self.retry_missing(g, id, &mut ready) {
                        continue;
                    }
                    g.nodes[id].failed = true;
                    if !g.nodes[id].optional {
                        self.show_include(g, goals, id, quiet_goals, &mut shown);
                        let msg = self.missing_error(&g.nodes[id].name, g.nodes[id].missing.as_deref().unwrap_or_default());
                        let on = may_carry_on && {
                            let e = errors.get_or_insert_with(|| Errors { started, ..Default::default() });
                            e.row += 1;
                            e.row < ERRORS_IN_A_ROW
                        };
                        crate::report(self, &msg, !self.opts.keep_going && !on);
                        status = 2;
                        if !self.opts.keep_going && !quiet_goals && !on {
                            if running > 0 {
                                self.err("*** Waiting for unfinished jobs....");
                            }
                            stop = true;
                        }
                    }
                    self.complete(g, id, &mut ready);
                    continue;
                }
                // Failed prerequisites: propagate.
                let dep_failed = g.nodes[id].deps.iter().chain(&g.nodes[id].oo).chain(&g.nodes[id].peer_deps).any(|&d| g.nodes[d].failed);
                if dep_failed || g.nodes[id].failed {
                    ready.remove(&(o, id));
                    g.nodes[id].failed = true;
                    if goals.contains(&id) && (self.opts.keep_going || errors.is_some()) && !g.nodes[id].optional {
                        self.err(&format!("Target '{}' not remade because of errors.", g.nodes[id].name));
                    }
                    self.complete(g, id, &mut ready);
                    continue;
                }
                if g.nodes[id].leaf {
                    ready.remove(&(o, id));
                    self.complete(g, id, &mut ready);
                    continue;
                }
                if !quiet_goals && self.considered.contains(&g.nodes[id].key) {
                    ready.remove(&(o, id));
                    self.complete(g, id, &mut ready);
                    continue;
                }
                // Another target's recipe makes this file too.
                if !making.is_empty() {
                    let n = &g.nodes[id];
                    if let Some(&by) = n.group.as_ref().and_then(|k| making.get(k)).or_else(|| making.get(&n.key)) {
                        ready.remove(&(o, id));
                        if g.nodes[by].state == St::Done {
                            self.made_by(g, id, by, &mut ready);
                        } else {
                            waiting.entry(by).or_default().push(id);
                        }
                        continue;
                    }
                }
                // A missing intermediate whose prerequisites are older than
                // every target needing it is not made; it is made later if a
                // parent has to be rebuilt anyway.
                if self.can_skip_intermediate(g, id) {
                    ready.remove(&(o, id));
                    g.nodes[id].vmtime = self.virtual_mtime(g, id);
                    g.nodes[id].skipped = true;
                    self.complete(g, id, &mut ready);
                    continue;
                }
                // Pick the rules to run (double-colon: every out-of-date one).
                let mut work: Vec<(Recipe, Vec<usize>, Vec<String>, Vec<String>)> = Vec::new();
                {
                    let n = &g.nodes[id];
                    // Prerequisite names as they are now (a vpath'd file that
                    // was rebuilt is used under its local name).
                    let fresh = |ids: &[usize], names: &[String]| -> Vec<String> {
                        if ids.len() == names.len() { ids.iter().map(|&d| g.nodes[d].file.clone()).collect() } else { names.to_vec() }
                    };
                    let mut rules: Vec<(Vec<usize>, Vec<String>, Option<Recipe>)> = vec![(n.deps.clone(), fresh(&n.deps, &n.dep_names), n.recipe.clone())];
                    rules.extend(n.dcolon.iter().map(|(d, nm, r)| (d.clone(), fresh(d, nm), r.clone())));
                    let dcolon = n.dc_rule || !n.dcolon.is_empty() || self.targets.get(&n.key).is_some_and(|t| t.double_colon);
                    for (deps, names, r) in rules {
                        let (need, newer) = self.out_of_date(g, id, &deps);
                        let need = need || (dcolon && deps.is_empty() && r.is_some());
                        if !need {
                            continue;
                        }
                        match r {
                            Some(r) => {
                                work.push((r, deps, names, newer));
                                if !dcolon {
                                    break;
                                }
                            }
                            None => {
                                // No recipe but out of date: counts as updated
                                // if the file does not exist (FORCE idiom) or
                                // a prerequisite changed.
                                g.nodes[id].rebuilt = true;
                            }
                        }
                    }
                }
                if work.is_empty() {
                    ready.remove(&(o, id));
                    self.complete(g, id, &mut ready);
                    continue;
                }
                if errors.as_ref().is_some_and(|e| !e.allow(g, &g.nodes[id])) {
                    // (As if it needed what failed.)
                    g.nodes[id].failed = true;
                    continue;
                }
                if !self.opts.question && !self.opts.touch && self.materialize(g, id, &mut ready) {
                    // Waits for the intermediates it needs.
                    continue;
                }
                if self.opts.question {
                    status = 1;
                    ready.remove(&(o, id));
                    g.nodes[id].rebuilt = true;
                    self.complete(g, id, &mut ready);
                    continue;
                }
                // Job slot.
                if running > 0 {
                    let ok = if self.not_parallel {
                        false
                    } else {
                        match &js {
                        Some(j) => {
                            if held + 1 > running {
                                true
                            } else if running < limit.max(64) && j.try_acquire() {
                                held += 1;
                                true
                            } else {
                                if token_req.is_none() {
                                    let c = Arc::new(AtomicBool::new(false));
                                    let tx2 = tx.clone();
                                    jobserver::acquire_async(j.clone(), c.clone(), move || {
                                        let _ = tx2.send(Ev::Token);
                                    });
                                    token_req = Some(c);
                                }
                                false
                            }
                        }
                        None => running < limit,
                        }
                    };
                    if !ok {
                        break;
                    }
                }
                ready.remove(&(o, id));
                if self.opts.touch {
                    let n = &g.nodes[id];
                    if !n.phony {
                        if !self.opts.silent {
                            self.host.write_out(format!("touch {}\n", n.file).as_bytes());
                        }
                        let done = match ar::split(&n.file) {
                            Some((archive, member)) => ar::touch(&self.resolve_path(archive), archive, member),
                            None => {
                                touch(&self.resolve_path(&n.file));
                                Ok(())
                            }
                        };
                        self.forget_mtime(&n.file);
                        if let Err(e) = done {
                            self.err(&e);
                            g.nodes[id].failed = true;
                            status = 2;
                            stop = !self.opts.keep_going;
                            self.complete(g, id, &mut ready);
                            continue;
                        }
                    }
                    g.nodes[id].rebuilt = true;
                    g.nodes[id].ran = true;
                    self.complete(g, id, &mut ready);
                    continue;
                }
                let recipe_file = work[0].0.file.clone();
                let mut lines = Vec::new();
                for (recipe, deps, names, newer) in work {
                    lines.extend(self.recipe_lines(g, id, &recipe, &deps, &names, newer));
                }
                // An error while expanding the recipe (a variable that
                // references itself): GNU make stops here.
                if let Some(f) = self.fatal.take() {
                    self.err(&f);
                    g.nodes[id].failed = true;
                    status = 2;
                    stop = true;
                    self.complete(g, id, &mut ready);
                    continue;
                }
                if lines.is_empty() {
                    // Empty recipe: the target counts as updated, nothing runs.
                    g.nodes[id].rebuilt = true;
                    self.complete(g, id, &mut ready);
                    continue;
                }
                let env = if g.nodes[id].scope.is_empty() {
                    env_global.clone()
                } else {
                    self.scope = g.nodes[id].scope.clone();
                    let e = Arc::new(self.recipe_env());
                    self.scope.clear();
                    e
                };
                started += 1;
                if started > total {
                    total = started;
                }
                // Recipes that print a line of their own (CC x.o) have the
                // count there; what a phony target says (help) stays as it is.
                let quiet = lines.iter().all(|l| l.silent);
                let prog = if progress && !(quiet && g.nodes[id].phony) {
                    let w = total.to_string().len();
                    if color {
                        format!("\x1b[1;34m[{started:>w$}/{total}]\x1b[0m ")
                    } else {
                        format!("[{started:>w$}/{total}] ")
                    }
                } else {
                    String::new()
                };
                if progress && self.level == 0 && total > 0 {
                    let pct = ((started.saturating_sub(1)) * 100 / total.max(1)) as u32;
                    if pct != taskbar_last {
                        taskbar_last = pct;
                        self.host.write_err(format!("\x1b]9;4;1;{pct}\x07").as_bytes());
                    }
                }
                let job = Job {
                    lines,
                    cwd: self.cwd.clone(),
                    env,
                    shell: shell.clone(),
                    flags: flags.clone(),
                    sync,
                    dry: self.opts.dry_run,
                    oneshell: self.oneshell,
                    target: g.nodes[id].name.clone(),
                    file: recipe_file,
                    progress: prog,
                    quiet,
                    prefix: prefix.clone(),
                    colors: self.colors,
                };
                g.nodes[id].ran = true;
                if let Some((archive, _)) = ar::split(&g.nodes[id].file) {
                    let t = self.mtime(archive);
                    g.archives.entry(Make::file_key(archive)).or_insert(t);
                }
                if !g.nodes[id].peers.is_empty() {
                    let n = &g.nodes[id];
                    if !n.dc_rule {
                        making.extend(n.peers.iter().map(|p| (Make::key(p), id)));
                    }
                    making.extend(n.group.clone().map(|k| (k, id)));
                }
                if goals.contains(&id) {
                    any_goal_ran = true;
                }
                running += 1;
                busy.push(id);
                max_par = max_par.max(running);
                let host = self.host.clone();
                if job.lines.iter().all(|l| job.nothing(&l.text)) {
                    let _ = tx.send(Ev::Done(id, run_job_contained(&*host, job)));
                    continue;
                }
                let tx2 = tx.clone();
                let view = qcore::signals::view();
                let spawn = qcore::pool::spawn(move || {
                    qcore::signals::set_view(view);
                    let r = run_job_contained(&*host, job);
                    let _ = tx2.send(Ev::Done(id, r));
                });
                if spawn.is_err() {
                    running -= 1;
                    g.nodes[id].failed = true;
                    status = 2;
                    self.complete(g, id, &mut ready);
                }
            }
            // Give back tokens we do not need.
            if let Some(j) = &js {
                while held > running.saturating_sub(1) {
                    j.release();
                    held -= 1;
                }
            }
            if running == 0 {
                if ready.is_empty() || stop {
                    break;
                }
                continue;
            }
            match rx.recv() {
                Ok(Ev::Token) => {
                    token_req = None;
                    held += 1;
                }
                Ok(Ev::Done(id, r)) => {
                    running -= 1;
                    busy.retain(|&b| b != id);
                    if !r.output.is_empty() {
                        self.host.write_out(&r.output);
                    }
                    let n = &g.nodes[id];
                    let member_was = n.archive.as_ref().and_then(|_| self.mtime(&n.file));
                    let was = (!n.peers.is_empty()).then(|| self.mtime(&n.file)).flatten();
                    self.forget_mtime(&n.file);
                    for p in &n.peers {
                        self.forget_mtime(p);
                    }
                    if r.status == 0 {
                        self.check_peers(n, was);
                        g.nodes[id].rebuilt = true;
                        if let Some(e) = &mut errors {
                            e.row = 0;
                        }
                        // Rebuilt targets live under their own name (GNU without GPATH).
                        if g.nodes[id].file != g.nodes[id].name {
                            let nm = g.nodes[id].name.clone();
                            g.nodes[id].file = nm.clone();
                            self.forget_mtime(&nm);
                        }
                    } else {
                        let killed = qcore::signals::pending_kill();
                        let is_int = r.status == 130 || qcore::interrupted();
                        if !is_int && !g.nodes[id].optional {
                            self.show_include(g, goals, id, quiet_goals, &mut shown);
                        }
                        let n = &g.nodes[id];
                        if is_int {
                            interrupted = true;
                            let file = n.recipe.as_ref().map(|r| r.file.to_string()).unwrap_or_default();
                            let what = match killed {
                                Some(1) => "Hangup",
                                Some(9) => "Killed",
                                Some(15) => "Terminated",
                                _ => "Interrupt",
                            };
                            self.host.write_err(format!("{prefix}: *** [{}: {}] {what}\n", loc(&file, r.failed_line), n.name).as_bytes());
                        } else if !n.optional {
                            let file = n.recipe.as_ref().map(|r| r.file.to_string()).unwrap_or_default();
                            self.host.write_err(format!("{prefix}: *** [{}: {}] Error {}\n", loc(&file, r.failed_line), n.name, r.status).as_bytes());
                            // Only a single command tells us which word was missing.
                            if r.status == 127 && !r.command.contains([';', '|', '&', '\n']) {
                                let hint = self.tool_hint(&command_word(&r.command), &env_global);
                                if !hint.is_empty() {
                                    self.host.write_err(hint.as_bytes());
                                }
                            }
                        }
                        // Delete a half-written target.
                        let precious = self.is_precious(&n.key) || n.phony;
                        if (is_int || self.delete_on_error) && !precious && !self.opts.dry_run {
                            let p = self.resolve_path(&n.file);
                            if n.archive.is_some() {
                                if self.mtime(&n.file) != member_was {
                                    self.err(&format!("*** Archive member '{}' may be bogus; not deleted", n.file));
                                }
                            } else if p.is_file() {
                                self.host.write_err(format!("{prefix}: *** Deleting file '{}'\n", n.file).as_bytes());
                                let _ = std::fs::remove_file(&p);
                                self.forget_mtime(&n.file);
                            }
                        }
                        failed_targets.push(n.name.clone());
                        if is_int || !n.optional {
                            status = if is_int { killed.map_or(130, |n| 128 + n as i32) } else { 2 };
                        }
                        g.nodes[id].failed = true;
                        // (A program that isn't there would fail everywhere.)
                        let on = may_carry_on && !is_int && !stop && r.status != 127 && {
                            let file = makes_a_file(g, &g.nodes[id]);
                            let e = errors.get_or_insert_with(|| Errors { started, ..Default::default() });
                            e.strict |= !file;
                            e.rules.extend(g.nodes[id].recipe.as_ref().map(|r| (r.file.clone(), r.line)));
                            e.row += 1;
                            if e.row == ERRORS_IN_A_ROW {
                                self.err(&format!("*** {ERRORS_IN_A_ROW} errors in a row.  Stop."));
                            }
                            e.row < ERRORS_IN_A_ROW
                        };
                        if !self.opts.keep_going && !quiet_goals && !on || is_int {
                            if running > 0 && !stop {
                                self.err("*** Waiting for unfinished jobs....");
                            }
                            stop = true;
                        }
                    }
                    self.complete(g, id, &mut ready);
                    for w in waiting.remove(&id).unwrap_or_default() {
                        self.made_by(g, w, id, &mut ready);
                    }
                }
                Err(_) => break,
            }
        }
        self.tell_goals(g, goals, &mut told, &mut counted, false);
        if let Some(c) = token_req {
            c.store(true, Ordering::SeqCst);
        }
        if let Some(j) = &js {
            while held > 0 {
                j.release();
                held -= 1;
            }
        }
        // Remove intermediate files this run created.
        if !self.opts.question && !self.opts.touch && !self.all_secondary {
            let mut del = Vec::new();
            for n in &g.nodes {
                if n.intermediate && n.ran && n.rebuilt && !n.phony && !self.secondary.contains(&n.key) && !self.is_precious(&n.key) {
                    let p = self.resolve_path(&n.file);
                    if self.opts.dry_run {
                        del.push(n.file.clone());
                    } else if p.is_file() && std::fs::remove_file(&p).is_ok() {
                        self.forget_mtime(&n.file);
                        del.push(n.file.clone());
                    }
                }
            }
            if !del.is_empty() && !self.opts.silent {
                self.host.write_out(format!("rm {}\n", del.join(" ")).as_bytes());
            }
        }
        if progress && self.level == 0 && total > 0 {
            self.host.write_err(b"\x1b]9;4;0;0\x07");
        }
        if progress && started > 0 && self.level == 0 {
            let secs = t0.elapsed().as_secs_f64();
            let paint = |s: &str, sgr: &str| if color { format!("\x1b[{sgr}m{s}\x1b[0m") } else { s.to_string() };
            let jobs = if max_par > 1 { format!(", up to {max_par} parallel jobs") } else { String::new() };
            let msg = if failed_targets.is_empty() {
                format!("{} {}\n", paint(&format!("{prefix}: {started} recipe{} run", if started == 1 { "" } else { "s" }), "32"), paint(&format!("in {secs:.2}s{jobs}"), "2"))
            } else {
                let mut f = failed_targets.clone();
                let more = if f.len() > 5 { format!(" (+{} more)", f.len() - 5) } else { String::new() };
                f.truncate(5);
                format!("{} {}\n", paint(&format!("{prefix}: {} failed: {}{more}", if failed_targets.len() == 1 { "target" } else { "targets" }, f.join(", ")), "1;31"), paint(&format!("({started} recipes run in {secs:.2}s)"), "2"))
            };
            self.host.write_err(msg.as_bytes());
            if let Some(n) = errors.as_ref().map(|e| started - e.started).filter(|n| *n > 0) {
                let what = if n == 1 { "recipe that doesn't" } else { "recipes that don't" };
                self.host.write_err(format!("{}\n", paint(&format!("{prefix}: went on with {n} more {what} need it; the next make does the rest"), "2")).as_bytes());
            }
        }
        if interrupted {
            status = 130;
        }
        (status, any_goal_ran)
    }

    /// Say which goals needed nothing, in their order. Those before a goal
    /// that is still being made (`busy`) don't wait for it.
    fn tell_goals(&self, g: &Graph, goals: &[usize], told: &mut [bool], counted: &mut std::collections::HashSet<usize>, busy: bool) {
        for (&id, told) in goals.iter().zip(told) {
            let n = &g.nodes[id];
            if *told || n.state != St::Done {
                if !*told && !busy {
                    break;
                }
                continue;
            }
            *told = true;
            if n.failed || g.newly_ran(id, counted) {
                continue;
            }
            self.msg(&if g.has_recipe(id) && !n.phony { format!("'{}' is up to date.", n.name) } else { format!("Nothing to be done for '{}'.", n.name) });
        }
    }

    /// Before an error in making a missing makefile: which `include` asked.
    fn show_include(&self, g: &Graph, goals: &[usize], id: usize, makefiles: bool, shown: &mut Vec<usize>) {
        if !makefiles {
            return;
        }
        let of = |&&i: &&usize| !g.nodes[i].optional && !shown.contains(&i) && g.subtree(&[i]).contains(&id);
        let Some(&goal) = goals.iter().find(of) else { return };
        shown.push(goal);
        if let Some((file, line)) = self.include_at.get(&g.nodes[goal].key).filter(|_| !self.exists(&g.nodes[goal].file)) {
            self.err(&format!("{file}:{line}: {}: No such file or directory", g.nodes[goal].name));
        }
    }

    /// Not an intermediate file, whatever it is made for (`.NOTINTERMEDIATE`).
    fn is_kept(&self, key: &str) -> bool {
        self.all_kept || !self.kept.is_empty() && (self.kept.contains(key) || self.kept.iter().any(|p| find_percent(p).is_some() && pattern_match(p, key).is_some()))
    }

    /// The file of the prerequisite `-lNAME`, by the patterns of .LIBPATTERNS: here or
    /// where `vpath` and VPATH say.
    fn library(&mut self, name: &str) -> Option<String> {
        let patterns = self.expand("$(.LIBPATTERNS)");
        let files: Vec<String> = words(&patterns).map(|p| subst_percent(p, name)).collect();
        files.iter().find_map(|f| if self.exists(f) { Some(f.clone()) } else { self.vpath_find(f) })
    }

    /// `.EXTRA_PREREQS`: what the target `name` needs that no automatic variable shows. Its
    /// own, or the one for all targets of the makefile.
    fn extra_prereqs(&mut self, name: &str, key: &str, scope: &[Arc<VarTable>]) -> Vec<String> {
        const VAR: &str = ".EXTRA_PREREQS";
        let own = self.target_vars.get(key).and_then(|t| t.get(VAR)).or_else(|| self.pattern_vars.iter().find(|(p, t)| t.contains_key(VAR) && pattern_match(p, name).is_some()).and_then(|(_, t)| t.get(VAR)));
        let of_all = own.is_none();
        let Some(value) = own.or_else(|| self.vars.get(VAR).filter(|_| self.targets.contains_key(key))).map(|d| d.value.clone()) else { return Vec::new() };
        let saved = std::mem::replace(&mut self.scope, scope.to_vec());
        let text = self.expand(&value);
        self.scope = saved;
        let list = self.split_words_glob(&text);
        // Those for all targets aren't for themselves.
        if of_all && list.iter().any(|d| Make::key(d) == key) { Vec::new() } else { list }
    }

    fn is_precious(&self, key: &str) -> bool {
        self.precious.contains(key) || self.precious.iter().any(|p| find_percent(p).is_some() && pattern_match(p, key).is_some())
    }

    fn hints_on(&self) -> bool {
        !self.env.iter().any(|(k, v)| k == "QMAKE_HINTS" && v == "0")
    }

    /// Newest prerequisite time of an intermediate (None if unknown).
    fn virtual_mtime(&self, g: &Graph, id: usize) -> Option<i128> {
        let n = &g.nodes[id];
        if n.deps.is_empty() {
            return None;
        }
        let mut v = i128::MIN;
        for &d in &n.deps {
            let dn = &g.nodes[d];
            let t = if dn.skipped { dn.vmtime } else { self.mtime(&dn.file) };
            v = v.max(t?);
        }
        Some(v)
    }

    fn can_skip_intermediate(&self, g: &Graph, id: usize) -> bool {
        let n = &g.nodes[id];
        if !n.intermediate || n.forced || n.phony || n.parents.is_empty() || n.recipe.is_none() || self.opts.always_make {
            return false;
        }
        if self.mtime(&n.file).is_some() {
            return false;
        }
        if n.deps.iter().chain(n.oo.iter()).any(|&d| g.nodes[d].rebuilt || g.nodes[d].ran || g.nodes[d].phony) {
            return false;
        }
        let Some(v) = self.virtual_mtime(g, id) else { return false };
        n.parents.iter().all(|&p| {
            let pn = &g.nodes[p];
            !pn.needed || (!pn.phony && self.target_time(&pn.file).is_some_and(|pm| pm >= v))
        })
    }

    /// Re-queue skipped intermediates that `id` needs. Returns true if
    /// `id` now waits for them.
    fn materialize(&self, g: &mut Graph, id: usize, ready: &mut BTreeSet<(usize, usize)>) -> bool {
        let mut any = false;
        for k in g.nodes[id].kids() {
            if !g.nodes[k].skipped {
                continue;
            }
            any = true;
            g.nodes[k].skipped = false;
            g.nodes[k].forced = true;
            g.nodes[k].state = St::Planned;
            for p in g.nodes[k].parents.clone() {
                let pn = &mut g.nodes[p];
                if pn.state == St::Done || !pn.needed {
                    continue;
                }
                if pn.pending == 0 {
                    ready.remove(&(pn.order, p));
                }
                pn.pending += 1;
            }
            ready.insert((g.nodes[k].order, k));
        }
        any
    }

    /// `.SECONDEXPANSION`: expand prerequisites of explicit rules again,
    /// with `$@` and `$*` set.
    pub fn second_expand(&mut self) {
        if !self.second_expansion {
            return;
        }
        let suffixes = self.suffix_list().to_string();
        for k in self.target_order.clone() {
            let Some(t) = self.targets.get(&k) else { continue };
            if !t.rules.iter().any(|r| r.deps.iter().chain(r.order_only.iter()).any(|d| d.contains('$'))) {
                continue;
            }
            let mut rules = t.rules.clone();
            for r in rules.iter_mut() {
                let plain: Vec<String> = r.deps.iter().filter(|d| !d.contains('$')).cloned().collect();
                self.auto = Some(Arc::new(Auto { target: k.clone(), deps: plain, newer: Vec::new(), order_only: Vec::new(), stem: r.stem.clone().unwrap_or_else(|| infer_stem(ar::member(&k), &suffixes)) }));
                self.scope = self.scope_for(&k, &k, &[]);
                // What comes after a `|` that was in a variable is order-only.
                let (mut late, mut bar) = (Vec::new(), false);
                for list in [&mut r.deps, &mut r.order_only] {
                    let mut out = Vec::with_capacity(list.len());
                    for d in list.iter() {
                        if d.contains('$') {
                            let e = self.expand(d);
                            let (now, oo) = e.split_once('|').unwrap_or((&e, ""));
                            let names = |s: &str| words(s).filter(|w| *w != "|").map(|s| Make::plain_name(s).to_string()).collect::<Vec<_>>();
                            if bar { late.extend(names(now)) } else { out.extend(names(now)) }
                            late.extend(names(oo));
                            bar |= e.contains('|');
                        } else if bar {
                            late.push(d.clone());
                        } else if d.contains('(') {
                            out.extend(words(d).map(|s| s.to_string()));
                        } else {
                            out.push(d.clone());
                        }
                    }
                    *list = ar::join_groups(out);
                }
                r.order_only.append(&mut late);
                self.auto = None;
                self.scope.clear();
            }
            if let Some(t) = self.targets.get_mut(&k) {
                t.rules = rules;
            }
        }
    }

    /// GNU's warning about a pattern rule's recipe that left out a target. `was` is the
    /// time of the target it was run for: one that didn't change that either (`@:`, for
    /// "never mind", as in FFmpeg's `%.h %_template.c:`) is no reason to warn.
    fn check_peers(&self, n: &Node, was: Option<i128>) {
        let Some(r) = n.recipe.as_ref().filter(|_| n.group.is_none() && !self.opts.dry_run) else { return };
        if self.mtime(&n.file).is_none_or(|now| was.is_some_and(|was| now <= was)) {
            return;
        }
        for p in n.peers.iter().filter(|p| self.mtime(p).is_none()) {
            self.host.write_err(format!("{}:{}: warning: pattern recipe did not update peer target '{p}'.\n", r.file, r.line).as_bytes());
        }
    }

    /// `id` was made by the recipe of `by`: share its result.
    fn made_by(&self, g: &mut Graph, id: usize, by: usize, ready: &mut BTreeSet<(usize, usize)>) {
        let failed = g.nodes[by].failed;
        let n = &mut g.nodes[id];
        n.ran = true;
        n.failed = failed;
        n.rebuilt = !failed;
        if !failed {
            n.file = n.name.clone();
        }
        self.complete(g, id, ready);
    }

    fn complete(&self, g: &mut Graph, id: usize, ready: &mut BTreeSet<(usize, usize)>) {
        g.nodes[id].state = St::Done;
        let parents = g.nodes[id].parents.clone();
        for p in parents {
            let pn = &mut g.nodes[p];
            if pn.state == St::Done || !pn.needed {
                continue;
            }
            pn.pending = pn.pending.saturating_sub(1);
            if pn.pending == 0 {
                ready.insert((pn.order, p));
            }
        }
    }

    fn progress_on(&self) -> bool {
        match self.vars.get("\u{1}progress").map(|v| v.value.as_str()) {
            Some("1") => true,
            Some("0") => false,
            _ => false,
        }
    }

    /// Explain a "command not found" and name installed alternatives.
    fn tool_hint(&self, cmd: &str, env: &[(String, String)]) -> String {
        if !self.hints_on() || cmd.is_empty() || cmd.contains(['/', '\\']) && std::path::Path::new(cmd).is_absolute() {
            return String::new();
        }
        let base = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
        let base = base.strip_suffix(".exe").unwrap_or(base);
        const SHELL_BUILTINS: &[&str] = &["printf", "echo", "test", "[", "cd", "exit", "true", "false", ":", "set", "export", "read", "eval", "exec", "command", "type", "unset", "trap", "wait", "umask", ".", "source"];
        if SHELL_BUILTINS.contains(&base) {
            return String::new();
        }
        let p = self.prefix();
        for (var, fam) in FAMILIES {
            if fam.contains(&base) {
                let alts: Vec<&str> = fam.iter().copied().filter(|a| *a != base && which(env, a).is_some()).collect();
                if alts.is_empty() {
                    return format!("{p}: hint: '{base}' is not installed (or not on PATH), and no alternative for {var} was found.\n");
                }
                return format!(
                    "{p}: hint: '{base}' is not installed (or not on PATH). Installed alternatives: {}.\n{p}: hint: try `make {var}={}` or set {var} in the environment.\n",
                    alts.join(", "),
                    alts[0]
                );
            }
        }
        if matches!(base, "cl" | "link" | "lib" | "nmake" | "rc" | "mt" | "dumpbin" | "ml64") {
            return format!("{p}: hint: '{base}' is an MSVC tool; run `vsenv` first (qpsh does this automatically for recipes).\n");
        }
        if matches!(base, "icx" | "icpx" | "ifx" | "ifort") {
            return format!("{p}: hint: '{base}' is an Intel oneAPI tool; run `oneapi` first.\n");
        }
        if base == "perl" {
            let git_perl = std::path::Path::new(r"C:\Program Files\Git\usr\bin\perl.exe");
            if git_perl.is_file() {
                return format!("{p}: hint: perl is not on PATH, but Git ships one: C:/Program Files/Git/usr/bin/perl.exe\n");
            }
        }
        format!("{p}: hint: '{base}' was not found on PATH.\n")
    }
}

/// `file:line` for messages; built-in rules have no line.
fn loc(file: &str, line: usize) -> String {
    if file.starts_with('<') { file.to_string() } else { format!("{file}:{line}") }
}

fn valid_env_name(k: &str) -> bool {
    let mut it = k.bytes();
    matches!(it.next(), Some(c) if c.is_ascii_alphabetic() || c == b'_') && it.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// `$*` for explicit rules: the target minus a known suffix.
fn infer_stem(name: &str, suffixes: &str) -> String {
    for s in words(suffixes) {
        if let Some(b) = name.strip_suffix(s) {
            return b.to_string();
        }
    }
    String::new()
}

/// Split an expanded recipe line at newlines that are not escaped by a
/// backslash (canned recipes from `define`).
fn split_recipe_lines(s: &str) -> Vec<String> {
    if !s.contains('\n') {
        return vec![s.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for l in s.split('\n') {
        cur.push_str(l);
        if cur.ends_with('\\') && cur.bytes().rev().take_while(|&c| c == b'\\').count() % 2 == 1 {
            cur.push('\n');
            continue;
        }
        out.push(std::mem::take(&mut cur));
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter().filter(|l| !l.trim().is_empty() || false).collect()
}

fn touch(p: &std::path::Path) {
    let now = qcore::file_time_now();
    match std::fs::OpenOptions::new().write(true).open(p) {
        Ok(f) => {
            let _ = f.set_modified(now);
        }
        Err(_) => {
            let _ = std::fs::File::create(p);
        }
    }
}

impl Graph {
    pub fn has_recipe(&self, id: usize) -> bool {
        let n = &self.nodes[id];
        if n.dc_parent {
            return n.deps.iter().any(|&d| self.nodes[d].dc_rule && self.nodes[d].recipe.is_some());
        }
        n.recipe.is_some() || n.dcolon.iter().any(|(_, _, r)| r.is_some())
    }

    /// `.WAIT`: none of what `after` need starts before `before` are finished, except what
    /// those need themselves.
    fn wait(&mut self, before: &[usize], after: &[usize]) {
        let reach = |g: &Graph, from: &[usize], waits: bool| {
            let mut seen: std::collections::HashSet<usize> = from.iter().copied().collect();
            let mut todo = from.to_vec();
            while let Some(i) = todo.pop() {
                let more = g.nodes[i].kids().into_iter().chain(g.nodes[i].waits.iter().copied().filter(|_| waits));
                todo.extend(more.filter(|&k| seen.insert(k)));
            }
            seen
        };
        let first = reach(self, before, true);
        for i in reach(self, after, false).difference(&first) {
            self.nodes[*i].waits.extend(before);
        }
    }

    pub fn has_recipe_or_deps(&self, id: usize) -> bool {
        let n = &self.nodes[id];
        self.has_recipe(id) || !n.deps.is_empty()
    }

    /// Did any recipe run in this node's subtree?
    pub fn file(&self, id: usize) -> &str {
        &self.nodes[id].file
    }

    /// The files that were made or found up to date.
    pub fn finished(&self) -> std::collections::HashSet<String> {
        let done = self.nodes.iter().filter(|n| n.state == St::Done && !n.failed && !n.skipped);
        done.flat_map(|n| std::iter::once(n.key.clone()).chain(n.peers.iter().filter(|_| n.rebuilt).map(|p| Make::key(p)))).collect()
    }

    /// Did anything run for `id` that isn't in `counted` yet? Adds to it.
    fn newly_ran(&self, id: usize, counted: &mut std::collections::HashSet<usize>) -> bool {
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = vec![id];
        let mut ran = false;
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let n = &self.nodes[i];
            ran |= n.ran && counted.insert(i);
            stack.extend(n.deps.iter().chain(&n.oo).chain(n.dcolon.iter().flat_map(|(d, _, _)| d)));
        }
        ran
    }

    pub fn key(&self, id: usize) -> &str {
        &self.nodes[id].key
    }

    pub fn failed(&self, id: usize) -> bool {
        self.nodes[id].failed
    }

    /// Failures in what only `-include`d makefiles need aren't errors.
    pub fn set_optional(&mut self, optional: &[usize], required: &[usize]) {
        for (list, value) in [(optional, true), (required, false)] {
            for i in self.subtree(list) {
                self.nodes[i].optional = value;
            }
        }
    }

    fn subtree(&self, ids: &[usize]) -> Vec<usize> {
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = ids.to_vec();
        let mut out = Vec::new();
        while let Some(i) = stack.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                out.push(i);
                stack.extend(self.nodes[i].kids());
            }
        }
        out
    }
}
