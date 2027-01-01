//! The page that `organic report FILE.html` writes: the libraries, their licences and
//! who needs what, as a drawing and as a table.

use crate::report::{kind, License, Report};
use qcore::page::{escape, tile};
use std::collections::BTreeMap;
use std::fmt::Write;

const SCRIPT: &str = "\
const g = document.querySelector('svg');
const edges = g ? [...g.querySelectorAll('path')] : [], nodes = g ? [...g.querySelectorAll('.node')] : [];
const all = (id, from, to) => {
  const seen = new Set([id]), todo = [id];
  while (todo.length) {
    const at = todo.pop();
    for (const e of edges) if (e.dataset[from] === at && !seen.has(e.dataset[to])) { seen.add(e.dataset[to]); todo.push(e.dataset[to]); }
  }
  return seen;
};
let kept = null;
const mark = id => {
  if (!g) return;
  g.classList.toggle('some', id !== null);
  if (id === null) return;
  const down = all(id, 'a', 'b'), up = all(id, 'b', 'a');
  for (const n of nodes) { n.classList.toggle('on', down.has(n.dataset.n) || up.has(n.dataset.n)); n.classList.toggle('me', n.dataset.n === id); }
  for (const e of edges) e.classList.toggle('on', down.has(e.dataset.a) && down.has(e.dataset.b) || up.has(e.dataset.a) && up.has(e.dataset.b));
};
for (const n of nodes) {
  n.addEventListener('mouseenter', () => mark(n.dataset.n));
  n.addEventListener('mouseleave', () => mark(kept));
  n.addEventListener('focus', () => mark(n.dataset.n));
  n.addEventListener('blur', () => mark(kept));
  n.addEventListener('click', () => { kept = kept === n.dataset.n ? null : n.dataset.n; mark(kept); });
  n.addEventListener('keydown', e => { if (e.key === 'Enter') n.dispatchEvent(new Event('click')); });
}
const find = document.getElementById('find'), rows = [...document.querySelectorAll('#libs tr[id]')];
find.addEventListener('input', () => {
  const words = find.value.toLowerCase().split(/\\s+/);
  let n = 0;
  for (const r of rows) { const t = r.textContent.toLowerCase(); r.hidden = !words.every(w => t.includes(w)); n += !r.hidden; }
  document.getElementById('none').hidden = n > 0;
});
";

const STYLE: &str = "\
svg { display: block; font: 12.5px \"Segoe UI\", system-ui, sans-serif; }
svg path { fill: none; stroke: color-mix(in srgb, var(--soft) 45%, var(--card)); stroke-width: 1.25; }
svg rect { fill: var(--card); stroke: color-mix(in srgb, var(--soft) 35%, var(--card)); }
svg text { fill: var(--text); }
svg .asked rect { fill: var(--wash); stroke: var(--mark); }
svg .asked text { font-weight: 600; }
svg .node { cursor: pointer; }
svg .node:focus { outline: none; }
svg .node:focus-visible rect, svg .me rect { stroke: var(--mark); stroke-width: 2.5; }
svg.some .node:not(.on) { opacity: .25; }
svg.some path { opacity: .25; }
svg.some path.on { stroke: var(--mark); opacity: 1; stroke-width: 1.75; }
.key { display: inline-block; width: 22px; height: 12px; border: 1px solid var(--line); border-radius: 3px; vertical-align: -1px; margin: 0 5px 0 0; background: var(--card); }
.key.asked { background: var(--wash); border-color: var(--mark); margin-left: 14px; }
.legend { font-size: 13px; }
#find { font: inherit; color: inherit; background: var(--page); border: 1px solid var(--line); border-radius: 6px; padding: 5px 10px; width: min(320px, 100%); margin: 6px 0 10px; }
#libs td:first-child { font-weight: 600; }
#libs td:nth-child(4) { min-width: 130px; }
#libs .what { min-width: 190px; }
.sub { display: block; font-weight: 400; font-size: 12.5px; color: var(--soft); }
.what { color: var(--soft); font-size: 13px; }
.look::before { content: \"\\26a0\\00a0\"; color: var(--warn); }
tr:target td { background: var(--wash); }
";

/// Columns of boxes: each library to the right of all that need it.
struct Drawing {
    /// Of each library: column and row.
    at: Vec<(usize, f64)>,
    edges: Vec<(usize, usize)>,
    columns: usize,
    rows: f64,
}

fn draw(r: &Report) -> Drawing {
    let n = r.libs.len();
    // A way through first, without the edges that lead back (packages may need each other).
    let mut order = Vec::with_capacity(n);
    let mut state = vec![0u8; n];
    let mut back = std::collections::HashSet::new();
    for root in r.roots().into_iter().chain(0..n) {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        let mut stack = vec![(root, 0)];
        while let Some((i, k)) = stack.last_mut() {
            let i = *i;
            let Some(&to) = r.libs[i].needs.get(*k) else {
                state[i] = 2;
                order.push(i);
                stack.pop();
                continue;
            };
            *k += 1;
            match state[to] {
                0 => {
                    state[to] = 1;
                    stack.push((to, 0));
                }
                1 => {
                    back.insert((i, to));
                }
                _ => {}
            }
        }
    }
    order.reverse();
    let needs: Vec<Vec<usize>> = (0..n).map(|i| r.libs[i].needs.iter().copied().filter(|t| !back.contains(&(i, *t))).collect()).collect();
    let mut column = vec![0usize; n];
    for &i in &order {
        for &t in &needs[i] {
            column[t] = column[t].max(column[i] + 1);
        }
    }
    // What a longer way shows already isn't drawn: everything would lead to the C runtime.
    let words = n.div_ceil(64);
    let mut reach = vec![vec![0u64; words]; n];
    let mut edges = Vec::new();
    for &i in order.iter().rev() {
        let mut mine = vec![0u64; words];
        // (The nearest first: what it reaches needs no edge of its own.)
        let mut to = needs[i].clone();
        to.sort_by_key(|t| column[*t]);
        for t in to {
            if mine[t / 64] >> (t % 64) & 1 == 0 {
                edges.push((i, t));
            }
            mine[t / 64] |= 1 << (t % 64);
            for (m, o) in mine.iter_mut().zip(&reach[t]) {
                *m |= o;
            }
        }
        reach[i] = mine;
    }
    let columns = column.iter().max().map_or(0, |c| c + 1);
    let mut by: Vec<Vec<usize>> = vec![Vec::new(); columns];
    for &i in &order {
        by[column[i]].push(i);
    }
    let rows = by.iter().map(Vec::len).max().unwrap_or(0) as f64;
    let mut at = vec![(0, 0.0); n];
    let place = |by: &[Vec<usize>], at: &mut Vec<(usize, f64)>| {
        for (c, v) in by.iter().enumerate() {
            for (k, &i) in v.iter().enumerate() {
                at[i] = (c, k as f64 + (rows - v.len() as f64) / 2.0);
            }
        }
    };
    place(&by, &mut at);
    // Each next to the middle of its neighbours, a few times.
    for round in 0..8 {
        for v in by.iter_mut() {
            let middle = |i: usize| {
                let ys: Vec<f64> = edges.iter().filter_map(|&(a, b)| if round % 2 == 0 { (b == i).then(|| at[a].1) } else { (a == i).then(|| at[b].1) }).collect();
                if ys.is_empty() { at[i].1 } else { ys.iter().sum::<f64>() / ys.len() as f64 }
            };
            let mut keyed: Vec<(f64, usize)> = v.iter().map(|&i| (middle(i), i)).collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
            *v = keyed.into_iter().map(|(_, i)| i).collect();
        }
        place(&by, &mut at);
    }
    Drawing { at, edges, columns, rows }
}

const BOX: (f64, f64) = (168.0, 26.0);
const STEP: (f64, f64) = (238.0, 34.0);

/// Text that fits a box, with an ellipsis if it has to be cut.
fn fit(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max - 1).collect::<String>() + "\u{2026}" }
}

fn graph(h: &mut String, r: &Report) {
    let d = draw(r);
    let (w, t) = (d.columns as f64 * STEP.0 - STEP.0 + BOX.0 + 4.0, d.rows * STEP.1 + 4.0);
    let _ = writeln!(h, "<div class=\"scroll\"><svg width=\"{w:.0}\" height=\"{t:.0}\" viewBox=\"-2 -2 {w:.0} {t:.0}\" role=\"group\" aria-label=\"Which package needs which\">");
    let xy = |i: usize| (d.at[i].0 as f64 * STEP.0, d.at[i].1 * STEP.1);
    for &(a, b) in &d.edges {
        let ((x1, y1), (x2, y2)) = (xy(a), xy(b));
        let (x1, y1, y2) = (x1 + BOX.0, y1 + BOX.1 / 2.0, y2 + BOX.1 / 2.0);
        let m = (x2 - x1).min(140.0) / 2.0;
        let _ = writeln!(h, "<path data-a=\"{a}\" data-b=\"{b}\" d=\"M{x1:.1} {y1:.1}C{:.1} {y1:.1} {:.1} {y2:.1} {x2:.1} {y2:.1}\"/>", x1 + m, x2 - m);
    }
    for (i, l) in r.libs.iter().enumerate() {
        let (x, y) = xy(i);
        let _ = writeln!(
            h,
            "<g class=\"node{}\" data-n=\"{i}\" tabindex=\"0\" role=\"button\" aria-label=\"{name} {version}\" transform=\"translate({x:.1} {y:.1})\"><title>{name} {version}</title><rect width=\"{}\" height=\"{}\" rx=\"5\"/><text x=\"9\" y=\"17.5\">{}</text></g>",
            if l.asked { " asked" } else { "" },
            BOX.0,
            BOX.1,
            escape(&fit(&l.name, 23)),
            name = escape(&l.name),
            version = escape(&l.version),
        );
    }
    h.push_str("</svg></div>\n");
}

pub fn page(r: &Report) -> String {
    let title = format!("{}: libraries", r.project);
    let mut h = qcore::page::start(&title, STYLE, SCRIPT);
    let asked = r.libs.iter().filter(|l| l.asked).count();
    let _ = writeln!(h, "<h1>{}</h1>\n<div class=\"soft\">What is installed for it, and what that needs</div>\n<div class=\"tiles\">", escape(&r.project));
    let mut licenses: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, l) in r.libs.iter().enumerate().filter(|(_, l)| l.license != License::Unknown) {
        licenses.entry(l.license.text()).or_default().push(i);
    }
    let unknown: Vec<usize> = (0..r.libs.len()).filter(|i| r.libs[*i].license == License::Unknown).collect();
    tile(&mut h, &r.libs.len().to_string(), if r.libs.len() == 1 { "package" } else { "packages" });
    tile(&mut h, &asked.to_string(), "asked for by the project");
    tile(&mut h, &licenses.len().to_string(), if licenses.len() == 1 { "licence" } else { "different licences" });
    if !unknown.is_empty() {
        tile(&mut h, &unknown.len().to_string(), "without a recorded licence");
    }
    h.push_str("</div>\n");
    if !r.missing.is_empty() {
        let _ = writeln!(h, "<section>\n<h2 class=\"look\">Not installed here</h2>\n<p>{}</p>\n<p class=\"soft\">The project asks for these, and this page doesn't have them. <code>organic sync</code> gets them.</p>\n</section>", escape(&r.missing.join(", ")));
    }
    if !r.libs.is_empty() {
        h.push_str("<section>\n<h2>What needs what</h2>\n<p class=\"soft\">Each package needs those to its right that a line leads to. Point at one to see only what it needs and what needs it; a click keeps that. A line is left out where others show the same way already: the table has them all.</p>\n<p class=\"soft legend\"><span class=\"key\"></span>needed by others<span class=\"key asked\"></span>asked for by the project</p>\n");
        graph(&mut h, r);
        h.push_str("</section>\n");
    }

    let link = |i: usize| format!("<a href=\"#p{i}\">{}</a>", escape(&r.libs[i].name));
    let links = |v: &[usize]| v.iter().map(|i| link(*i)).collect::<Vec<_>>().join(", ");
    let mut by: Vec<(&str, Vec<usize>)> = licenses.into_iter().collect();
    by.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(b.0)));
    h.push_str("<section>\n<h2>Licences</h2>\n<div class=\"scroll\"><table>\n<tr><th>Licence</th><th class=\"n\">Packages</th><th></th></tr>\n");
    if !unknown.is_empty() {
        let _ = writeln!(h, "<tr><td class=\"look\">Not recorded</td><td class=\"n\">{}</td><td>{}</td></tr>", unknown.len(), links(&unknown));
    }
    for (l, v) in by {
        let odd = matches!(r.libs[v[0]].license, License::Other(_));
        let _ = writeln!(h, "<tr><td>{}{}</td><td class=\"n\">{}</td><td>{}</td></tr>", escape(l), if odd { "<span class=\"sub\">as the package says it, not an SPDX name</span>" } else { "" }, v.len(), links(&v));
    }
    h.push_str("</table></div>\n</section>\n");

    let mut needed: Vec<Vec<usize>> = vec![Vec::new(); r.libs.len()];
    for (i, l) in r.libs.iter().enumerate() {
        for &n in &l.needs {
            needed[n].push(i);
        }
    }
    h.push_str("<section>\n<h2>Packages</h2>\n<input id=\"find\" type=\"search\" placeholder=\"Find a name, licence or source\" aria-label=\"Find a name, licence or source\">\n<div class=\"scroll\"><table id=\"libs\">\n<tr><th>Name</th><th>Version</th><th>From</th><th>Licence</th><th>Needs</th><th>Needed by</th></tr>\n");
    for (i, l) in r.libs.iter().enumerate() {
        let file = l.package.as_ref().or(l.sources.first());
        // (Only what is an address: the records are other people's.)
        let from = match file.map(|f| f.url.strip_prefix("git+").unwrap_or(&f.url)).filter(|u| u.starts_with("https://")) {
            Some(u) => format!("<a href=\"{}\" rel=\"noreferrer\">{}</a>", escape(u), escape(&l.from)),
            None => escape(&l.from),
        };
        let what = if kind(l.what) == "library" { String::new() } else { format!("<span class=\"sub\">{}</span>", if kind(l.what) == "data" { "data" } else { "program" }) };
        let by = match (l.asked, needed[i].is_empty()) {
            (true, true) => "the project".to_string(),
            (true, false) => format!("the project, {}", links(&needed[i])),
            (false, _) => links(&needed[i]),
        };
        let _ = writeln!(h, "<tr id=\"p{i}\"><td class=\"whole\">{}{what}</td><td class=\"whole\">{}</td><td class=\"whole\">{from}</td><td>{}</td><td class=\"what\">{}</td><td class=\"what\">{by}</td></tr>", escape(&l.name), escape(&l.version), if l.license == License::Unknown { "<span class=\"soft\">not recorded</span>".into() } else { escape(l.license.text()) }, links(&l.needs));
    }
    h.push_str("</table></div>\n<p class=\"soft\" id=\"none\" hidden>Nothing like that here.</p>\n</section>\n");
    qcore::page::end(&mut h, &format!("Written by organic {} (organic report). `organic report sbom.cdx.json` or `sbom.spdx.json` has the same for other programs.", crate::VERSION).replace('`', ""), SCRIPT);
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Lib, What};

    fn lib(name: &str, needs: &[usize]) -> Lib {
        Lib { name: name.into(), version: "1".into(), from: "test".into(), what: What::Library, license: License::Unknown, package: None, sources: Vec::new(), home: String::new(), purl: String::new(), asked: name == "a", needs: needs.to_vec() }
    }

    #[test]
    fn a_drawing() {
        // a needs b and c, b needs c; c and d need each other.
        let r = Report { project: "<p>".into(), libs: vec![lib("a", &[1, 2]), lib("b", &[2]), lib("c", &[3]), lib("d<", &[2])], missing: vec!["gone".into()] };
        let d = draw(&r);
        assert_eq!(d.at.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1, 2, 3]);
        // (a to c is there by way of b.)
        let mut e = d.edges.clone();
        e.sort_unstable();
        assert_eq!(e, [(0, 1), (1, 2), (2, 3)]);
        let p = page(&r);
        assert!(!p.contains("<p>:") && !p.contains("d<<") && p.contains("d&lt;") && p.contains("gone") && p.contains("the project"), "{p}");
        page(&Report { project: String::new(), libs: Vec::new(), missing: vec!["gone".into()] });
    }
}
