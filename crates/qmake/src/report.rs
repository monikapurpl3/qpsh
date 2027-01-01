//! `make --log=FILE.html`: the log as a page, made when everything is over. While make
//! runs it writes its log as ever and remembers of each recipe only what [`Ran`] has.

use qcore::page::{escape, escape_to, time};
use std::collections::HashSet;
use std::fmt::Write;

/// A recipe that ran.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub target: String,
    pub dir: String,
    pub commands: Vec<String>,
    /// Seconds after make started.
    pub from: f64,
    pub to: f64,
    pub status: i32,
    /// How long the log was when it started: where to look for it.
    pub at: u64,
    /// It ran make again, whose recipes are here as well.
    pub recursive: bool,
}

/// What the page is about.
pub struct About<'a> {
    pub command: String,
    pub dir: String,
    pub status: i32,
    pub secs: f64,
    pub log: &'a str,
    pub ran: Vec<Ran>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Plain,
    Command,
    Warning,
    Error,
}

/// What a line of the log is, as compilers, linkers and make write them.
fn kind(line: &str, commands: &HashSet<&str>) -> Kind {
    let own = line.strip_prefix('[').and_then(|l| l.split_once("] ")).filter(|(n, _)| n.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'/' | b' '))).map_or(line, |(_, l)| l);
    if commands.contains(own) {
        return Kind::Command;
    }
    let low = line.to_ascii_lowercase();
    // `error:`, `error C2065:`, `fatal error LNK1120:`, but not `-Werror` or `errors.c:`.
    let says = |word: &str| {
        low.match_indices(word).any(|(i, _)| {
            let after = &low[i + word.len()..];
            let code = after.strip_prefix(' ').is_some_and(|a| {
                let letters = a.bytes().take_while(u8::is_ascii_lowercase).count();
                let digits = a[letters..].bytes().take_while(u8::is_ascii_digit).count();
                (1..=5).contains(&letters) && digits >= 3 && a[letters + digits..].starts_with([':', ' '])
            });
            (i == 0 || matches!(low.as_bytes()[i - 1], b' ' | b'\t' | b':')) && (after.starts_with(':') || code)
        })
    };
    let make = line.contains("*** ") && line.split(": ").next().is_some_and(|m| m.contains("make"));
    if line.ends_with("(ignored)") || says("warning") {
        Kind::Warning
    } else if make || says("error") || low.contains("undefined reference to") || low.contains("unresolved external symbol") {
        Kind::Error
    } else {
        Kind::Plain
    }
}

const SCRIPT: &str = "\
const tip = document.getElementById('tip');
const show = e => {
  const a = e.target.closest('[data-t]');
  tip.hidden = !a;
  if (!a) return;
  tip.textContent = a.dataset.t;
  const r = a.getBoundingClientRect();
  tip.style.left = Math.max(8, Math.min(r.left, innerWidth - tip.offsetWidth - 8)) + 'px';
  tip.style.top = (r.top > tip.offsetHeight + 12 ? r.top - tip.offsetHeight - 6 : r.bottom + 6) + 'px';
};
for (const t of ['mouseover', 'focusin']) document.addEventListener(t, show);
addEventListener('scroll', () => tip.hidden = true, true);
";

const STYLE: &str = "\
.ok::before { content: \"\\2714\\00a0\"; color: var(--good); }
.no::before { content: \"\\2716\\00a0\"; color: var(--bad); }
.lanes { position: relative; margin: 14px 0 6px; }
.lanes a { position: absolute; height: 14px; min-width: 2px; background: var(--mark); border-radius: 0 4px 4px 0; border-right: 2px solid var(--card); }
.lanes a.f { background: var(--bad); }
.lanes a:hover, .lanes a:focus-visible { outline: 2px solid var(--text); outline-offset: 0; z-index: 1; }
.lanes i { position: absolute; top: 0; bottom: 0; border-left: 1px solid var(--line); }
.axis { position: relative; height: 20px; font-size: 12px; color: var(--soft); font-variant-numeric: tabular-nums; }
.axis span { position: absolute; transform: translateX(-50%); white-space: nowrap; }
.axis span:first-child { transform: none; }
#tip { position: fixed; z-index: 9; max-width: 520px; background: var(--text); color: var(--card); padding: 5px 10px; border-radius: 6px; font-size: 13px; white-space: pre-line; pointer-events: none; overflow-wrap: anywhere; }
.bar { display: inline-block; height: 10px; min-width: 2px; background: var(--mark); border-radius: 0 4px 4px 0; }
.log pre { content-visibility: auto; contain-intrinsic-size: auto 8000px; }
.c { font-weight: 600; }
.w, .e { display: inline-block; width: 100%; padding-left: 8px; border-left: 3px solid var(--warn); background: var(--warn-wash); }
.e { border-color: var(--bad); background: var(--bad-wash); }
:target { outline: 2px solid var(--mark); }
.found { list-style: none; margin: 8px 0 0; padding: 0; }
.found li { margin: 0 0 4px; }
.found a { text-decoration: none; display: block; }
.found a:hover { text-decoration: underline; }
";

/// So many of the worst are shown before the log itself.
const SHOWN: usize = 50;
/// More bars than this nobody can tell apart.
const BARS: usize = 3000;
const SLOWEST: usize = 25;

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn page(a: &About) -> String {
    let commands: HashSet<&str> = a.ran.iter().flat_map(|r| &r.commands).flat_map(|c| c.lines()).filter(|c| !c.trim().is_empty()).collect();
    let lines: Vec<(&str, Kind)> = a.log.lines().map(|l| (l, kind(l, &commands))).collect();
    let of = |k: Kind| lines.iter().enumerate().filter(|(_, l)| l.1 == k).map(|(i, l)| (i + 1, l.0)).collect::<Vec<_>>();
    let (errors, warnings) = (of(Kind::Error), of(Kind::Warning));
    // The line that a recipe starts at, for links to it.
    let mut starts: Vec<u64> = vec![0];
    starts.extend(a.log.bytes().enumerate().filter(|(_, c)| *c == b'\n').map(|(i, _)| i as u64 + 1));
    let line_of = |at: u64| starts.partition_point(|s| *s <= at).clamp(1, lines.len().max(1));
    let own: Vec<&Ran> = a.ran.iter().filter(|r| !r.recursive).collect();

    let mut h = qcore::page::start(&format!("{} - {}", a.command, if a.status == 0 { "finished" } else { "failed" }), STYLE, SCRIPT);
    let _ = writeln!(h, "<h1>{}</h1>", escape(&a.command));
    let result = if a.status == 0 { "<span class=\"ok\">Finished</span>".to_string() } else { format!("<span class=\"no\">Failed with status {}</span>", a.status) };
    let _ = writeln!(h, "<div>{result} <span class=\"soft\">in {}</span></div>", escape(&a.dir));
    h.push_str("<div class=\"tiles\">\n");
    qcore::page::tile(&mut h, &time(a.secs), "in all");
    qcore::page::tile(&mut h, &own.len().to_string(), if own.len() == 1 { "recipe" } else { "recipes" });
    qcore::page::tile(&mut h, &errors.len().to_string(), if errors.len() == 1 { "line with an error" } else { "lines with errors" });
    qcore::page::tile(&mut h, &warnings.len().to_string(), if warnings.len() == 1 { "warning" } else { "warnings" });
    h.push_str("</div>\n");

    let found = |h: &mut String, what: &[(usize, &str)], class: &str| {
        h.push_str("<ul class=\"found\">\n");
        for (n, l) in what.iter().take(SHOWN) {
            let _ = writeln!(h, "<li><a href=\"#L{n}\"><code class=\"{class}\">{}</code></a></li>", escape(l.trim()));
        }
        h.push_str("</ul>\n");
        if what.len() > SHOWN {
            let _ = writeln!(h, "<p class=\"soft\">The first {SHOWN} of {}. The log below has them all.</p>", what.len());
        }
    };
    if !errors.is_empty() {
        h.push_str("<section>\n<h2>Errors</h2>\n");
        found(&mut h, &errors, "e");
        h.push_str("</section>\n");
    }
    if !warnings.is_empty() {
        let _ = writeln!(h, "<section>\n<details{}><summary><b>{}</b></summary>", if errors.is_empty() && warnings.len() <= 10 { " open" } else { "" }, plural(warnings.len(), "warning", "warnings"));
        found(&mut h, &warnings, "w");
        h.push_str("</details>\n</section>\n");
    }
    let mut linked: HashSet<usize> = errors.iter().chain(&warnings).map(|(n, _)| *n).collect();
    if !own.is_empty() {
        when(&mut h, &own, a.secs, &line_of, &mut linked);
    }

    h.push_str("<section class=\"log\">\n<h2>Log</h2>\n");
    for (i, part) in lines.chunks(500).enumerate() {
        h.push_str("<pre>");
        for (k, (l, kind)) in part.iter().enumerate() {
            let n = i * 500 + k + 1;
            let class = match kind {
                Kind::Plain => "",
                Kind::Command => "c",
                Kind::Warning => "w",
                Kind::Error => "e",
            };
            let marked = !class.is_empty() || linked.contains(&n);
            if marked {
                h.push_str("<span");
                if linked.contains(&n) {
                    let _ = write!(h, " id=\"L{n}\"");
                }
                if !class.is_empty() {
                    let _ = write!(h, " class=\"{class}\"");
                }
                h.push('>');
            }
            escape_to(l, &mut h);
            h.push_str(if marked { "</span>\n" } else { "\n" });
        }
        h.push_str("</pre>\n");
    }
    h.push_str("</section>\n<div id=\"tip\" hidden></div>\n");
    qcore::page::end(&mut h, "Written by qpsh's make (--log).", SCRIPT);
    h
}

/// When each recipe ran, next to those that ran at the same time, and which took longest.
fn when(h: &mut String, ran: &[&Ran], secs: f64, line_of: &dyn Fn(u64) -> usize, linked: &mut HashSet<usize>) {
    let total = ran.iter().map(|r| r.to).fold(secs, f64::max).max(1e-3);
    let took = |r: &Ran| (r.to - r.from).max(0.0);
    let mut longest: Vec<&Ran> = ran.to_vec();
    longest.sort_by(|a, b| took(b).total_cmp(&took(a)));
    let mut bars: Vec<&Ran> = longest.iter().take(BARS).copied().collect();
    bars.sort_by(|a, b| a.from.total_cmp(&b.from));
    let mut ends: Vec<f64> = Vec::new();
    let mut body = String::new();
    for r in bars {
        let lane = ends.iter().position(|e| *e <= r.from).unwrap_or_else(|| {
            ends.push(0.0);
            ends.len() - 1
        });
        ends[lane] = r.to;
        let n = line_of(r.at);
        linked.insert(n);
        let failed = if r.status == 0 { String::new() } else { format!("\n\u{2716} status {}", r.status) };
        let _ = writeln!(
            body,
            "<a href=\"#L{n}\"{} style=\"left:{:.3}%;width:{:.3}%;top:{}px\" data-t=\"{}\" aria-label=\"{}\"></a>",
            if r.status == 0 { "" } else { " class=\"f\"" },
            r.from / total * 100.0,
            took(r) / total * 100.0,
            lane * 17,
            escape(&format!("{}\n{}, from {} on{failed}", r.target, time(took(r)), time(r.from))),
            escape(&format!("{}, {}", r.target, time(took(r)))),
        );
    }
    let _ = writeln!(h, "<section>\n<h2>When each recipe ran</h2>\n<p class=\"soft\">One bar for each, those that ran at the same time below each other.{} Click one for its place in the log.</p>", if ran.len() > BARS { format!(" (The {BARS} longest of {}.)", ran.len()) } else { String::new() });
    let _ = writeln!(h, "<div class=\"lanes\" style=\"height:{}px\">", ends.len() * 17);
    // Four to eight round steps.
    let step = [0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0, 14400.0, 43200.0, 86400.0].into_iter().find(|s| total / s <= 8.0).unwrap_or(total);
    let ticks: Vec<f64> = (0..).map(|i| i as f64 * step).take_while(|t| *t <= total * 0.97).collect();
    for t in &ticks {
        let _ = write!(h, "<i style=\"left:{:.3}%\"></i>", t / total * 100.0);
    }
    let _ = write!(h, "\n{body}</div>\n<div class=\"axis\">");
    for t in &ticks {
        let text = if *t == 0.0 { "0".into() } else if step < 1.0 { format!("{} s", (t * 1000.0).round() / 1000.0) } else if *t < 60.0 { format!("{t:.0} s") } else { time(*t).replace(" 0 s", "").replace(" 0 min", "") };
        let _ = write!(h, "<span style=\"left:{:.3}%\">{text}</span>", t / total * 100.0);
    }
    h.push_str("</div>\n</section>\n");

    let most = took(longest[0]).max(1e-9);
    let dirs = ran.iter().any(|r| r.dir != ran[0].dir);
    let _ = writeln!(h, "<section>\n<h2>{}</h2>\n<div class=\"scroll\"><table>\n<tr><th>Target</th>{}<th class=\"n\">Time</th><th style=\"width:30%\"></th></tr>", if ran.len() > SLOWEST { format!("The {SLOWEST} that took longest") } else { "How long each took".into() }, if dirs { "<th>In</th>" } else { "" });
    for r in longest.iter().take(SLOWEST) {
        let n = line_of(r.at);
        linked.insert(n);
        let _ = writeln!(
            h,
            "<tr><td class=\"long\"><a href=\"#L{n}\"{}>{}</a></td>{}<td class=\"n\">{}</td><td><span class=\"bar\" style=\"width:{:.1}%\"></span></td></tr>",
            if r.status == 0 { "" } else { " class=\"no\"" },
            escape(&r.target),
            if dirs { format!("<td class=\"soft\">{}</td>", escape(&r.dir)) } else { String::new() },
            time(took(r)),
            took(r) / most * 100.0
        );
    }
    h.push_str("</table></div>\n</section>\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let commands = HashSet::from(["cc -c a.c"]);
        for (l, k) in [
            ("cc -c a.c", Kind::Command),
            ("[ 3/10] cc -c a.c", Kind::Command),
            ("a.c:3:5: error: 'x' undeclared", Kind::Error),
            ("a.c(3): error C2065: 'x': undeclared identifier", Kind::Error),
            ("LINK : fatal error LNK1120: 1 unresolved externals", Kind::Error),
            ("a.o: undefined reference to `f'", Kind::Error),
            ("make[1]: *** [Makefile:3: a.o] Error 1", Kind::Error),
            ("make: [Makefile:3: a.o] Error 1 (ignored)", Kind::Warning),
            ("a.c:3:5: warning: unused variable 'x' [-Wunused-variable]", Kind::Warning),
            ("cl : Command line warning D9002 : ignoring unknown option", Kind::Warning),
            ("cc -Werror -c errors.c", Kind::Plain),
            ("checking for strerror... yes", Kind::Plain),
            ("0 errors, 0 warnings", Kind::Plain),
            ("compiling src/error.c", Kind::Plain),
        ] {
            assert_eq!(kind(l, &commands), k, "{l}");
        }
    }

    #[test]
    fn a_page() {
        let ran = |t: &str, from, to, at, status| Ran { target: t.into(), dir: "C:/p".into(), commands: vec![format!("cc -c {t}")], from, to, at, status, recursive: false };
        let log = "# make\n# in C:/p\ncc -c a<b>.c\ncc -c b.c\nb.c:1:1: error: <script>alert(1)</script>\nmake: *** [Makefile:2: b.c] Error 1\n";
        let p = page(&About { command: "make -j2".into(), dir: "C:/p".into(), status: 2, secs: 2.0, log, ran: vec![ran("a<b>.c", 0.0, 1.0, 17, 0), ran("b.c", 0.5, 2.0, 30, 1)] });
        assert!(!p.contains("<script>alert") && !p.contains("a<b>"), "{p}");
        // Two at the same time: two rows. Each bar leads to its command.
        assert!(p.contains("top:0px") && p.contains("top:17px"), "{p}");
        assert!(p.contains("<span id=\"L3\" class=\"c\">cc -c a&lt;b&gt;.c</span>") && p.contains("<span id=\"L4\" class=\"c\">cc -c b.c</span>"), "{p}");
        assert!(p.contains("Failed with status 2") && p.contains("href=\"#L5\""), "{p}");
    }
}
