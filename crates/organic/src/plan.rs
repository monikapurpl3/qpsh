//! What organic would build on this PC, shown at once before it does.
//! Building runs somebody else's build files with the user's rights, and a
//! name with a typo in it can be another library in one of the indexes. So
//! the user decides, with everything on the screen that helps to.

use crate::sources::{norm, quoted, Place};
use crate::value::{parse_json, plain_text};
use crate::{net, source::Spec};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Before anything is added: what `scan --add` found is a guess.
    Always,
    /// Before something is built.
    ToBuild,
    /// `--yes`: show it and go on.
    Never,
}

/// A library that organic builds itself, or has ConanCenter's recipe build.
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub name: String,
    pub version: String,
    pub spec: String,
    /// Who says where the source is: "Homebrew's index", "the address you gave".
    pub from: String,
    pub about: String,
    /// What the user typed, if that is another name.
    pub typed: Option<String>,
    pub needed_by: Option<String>,
    /// What its recipe can bring as well.
    pub brings: Vec<String>,
    /// Where it comes from if this doesn't build.
    pub also: Vec<&'static str>,
}

#[derive(Default)]
pub struct Plan {
    pub build: Vec<Item>,
    /// What vcpkg builds, and what those need (None: vcpkg couldn't say).
    pub vcpkg: Vec<String>,
    pub vcpkg_needs: Option<Vec<String>>,
    /// From conda-forge.
    pub ready: Vec<String>,
    /// Ready-made ones from another place, by place.
    pub elsewhere: Vec<(String, Vec<String>)>,
    /// A name that was typed, and libraries with nearly the same one.
    pub similar: Vec<(String, Vec<String>)>,
}

impl Plan {
    pub fn builds(&self) -> bool {
        !self.build.is_empty() || !self.vcpkg.is_empty() || self.vcpkg_needs.as_ref().is_some_and(|n| !n.is_empty())
    }

    pub fn text(&self) -> String {
        // Names and descriptions are other people's: no line of theirs may look
        // like one of ours.
        let one = |s: &String| plain_text(s);
        let all = |v: &[String]| v.iter().map(one).collect::<Vec<_>>();
        let build = self.build.iter().map(|i| Item { name: one(&i.name), version: one(&i.version), spec: one(&i.spec), from: one(&i.from), about: one(&i.about), typed: i.typed.as_ref().map(one), needed_by: i.needed_by.as_ref().map(one), brings: all(&i.brings), also: i.also.clone() });
        let clean = Plan { build: build.collect(), vcpkg: all(&self.vcpkg), vcpkg_needs: self.vcpkg_needs.as_ref().map(|v| all(v)), ready: all(&self.ready), elsewhere: self.elsewhere.iter().map(|(p, n)| (one(p), all(n))).collect(), similar: self.similar.iter().map(|(t, l)| (one(t), all(l))).collect() };
        clean.lines()
    }

    fn lines(&self) -> String {
        let mut s = String::new();
        if self.builds() {
            s.push_str("These libraries have to be built on this PC:\n\n");
        }
        for i in &self.build {
            s.push_str(&format!("  {}{}, from {}", i.name, if i.version.is_empty() || i.version == "0" { String::new() } else { format!(" {}", i.version) }, i.from));
            if let Some(t) = &i.typed {
                s.push_str(&format!("; you asked for {t}"));
            }
            if let Some(b) = &i.needed_by {
                s.push_str(&format!("; {b} needs it"));
            }
            s.push('\n');
            let place = match Spec::parse(&i.spec) {
                Ok(Spec::Conan(r)) => format!("https://conan.io/center/recipes/{}", r.split('/').next().unwrap_or("")),
                Ok(Spec::Autotools) => "https://ftp.gnu.org/gnu/ (organic knows their checksums)".into(),
                _ => i.spec.split('#').next().unwrap_or("").to_string(),
            };
            let brings = if i.brings.is_empty() { String::new() } else { format!("its recipe can bring {}", i.brings.join(", ")) };
            let also = if i.also.is_empty() { String::new() } else { format!("if it doesn't build, from {}", i.also.join(" or ")) };
            for l in [&i.about, &place, &brings, &also].into_iter().filter(|l| !l.is_empty()) {
                s.push_str(&format!("      {l}\n"));
            }
        }
        if !self.vcpkg.is_empty() {
            s.push_str(&format!("  with vcpkg: {}\n", self.vcpkg.join(", ")));
        }
        match &self.vcpkg_needs {
            Some(n) if !n.is_empty() => s.push_str(&format!("      {}: {}\n", if self.vcpkg.is_empty() { "with vcpkg" } else { "and what they need" }, n.join(", "))),
            None if !self.vcpkg.is_empty() => s.push_str("      and what they need: vcpkg isn't here yet and will say so\n"),
            _ => {}
        }
        if !self.elsewhere.is_empty() {
            s.push_str(&format!("{}These ready-made packages are not from conda-forge:\n\n", if self.builds() { "\n" } else { "" }));
            for (place, names) in &self.elsewhere {
                s.push_str(&format!("  {}\n      from {place}\n", names.join(", ")));
            }
        }
        if !self.ready.is_empty() {
            s.push_str(&format!("{}Ready-made, from conda-forge: {}\n", if self.builds() || !self.elsewhere.is_empty() { "\n" } else { "" }, self.ready.join(", ")));
        }
        s.push('\n');
        if self.builds() {
            s.push_str("Building runs their build files with your rights. Nobody at qpsh has checked them.\nTools they need that are missing (CMake, NASM, perl...) come from conda-forge.\n");
        }
        if !self.elsewhere.is_empty() {
            s.push_str("Whoever offers these has their programs run here with your rights.\n");
        }
        for (typed, like) in &self.similar {
            s.push_str(&format!("Did you mean {} instead of {typed}?\n", like.join(" or ")));
        }
        s
    }

    /// Show the plan and ask. True: go on.
    pub fn confirm(&self, ctx: &mut qcore::Ctx, ask: Ask) -> bool {
        if !self.builds() && self.elsewhere.is_empty() && (ask != Ask::Always || self.ready.is_empty()) {
            return true;
        }
        let _ = ctx.stdout.flush();
        let _ = write!(ctx.stderr, "\n{}", self.text());
        if ask == Ask::Never {
            let _ = writeln!(ctx.stderr);
            return true;
        }
        let what = if self.builds() { "Build" } else { "Add" };
        if !ctx.stdin_tty {
            let _ = writeln!(ctx.stderr, "organic: nothing was changed. Nobody can be asked here: to {} them, use --yes", what.to_lowercase());
            return false;
        }
        let _ = write!(ctx.stderr, "{what} them? [y/N] ");
        let _ = ctx.stderr.flush();
        let mut line = Vec::new();
        let mut b = [0u8];
        while let Ok(1) = ctx.stdin.read(&mut b) {
            if b[0] == b'\n' {
                break;
            }
            line.push(b[0]);
        }
        let yes = !qcore::interrupted() && matches!(String::from_utf8_lossy(&line).trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !yes {
            let _ = writeln!(ctx.stderr, "organic: nothing was changed");
        }
        yes
    }
}

// ------------------------------------------------------- nearly the same name

/// How many letters are wrong, missing, too many or swapped with the next.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            rows[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let same = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
                let mut d = same.min(rows[i - 1][j] + 1).min(rows[i][j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    d = d.min(rows[i - 2][j - 2] + 1);
                }
                d
            };
        }
    }
    rows[a.len()][b.len()]
}

/// The libraries in `known` that `name` may be a typo of, the nearest first.
pub fn similar<'a>(name: &str, known: impl Iterator<Item = &'a String>) -> Vec<String> {
    let name = name.to_ascii_lowercase();
    let most = match name.len() {
        0..=2 => return Vec::new(),
        3..=7 => 1,
        _ => 2,
    };
    let own = norm(&name);
    let mut v: Vec<(usize, &String)> = known.filter(|k| k.len().abs_diff(name.len()) <= most && norm(k) != own).map(|k| (distance(&name, k), k)).filter(|(d, _)| *d <= most).collect();
    v.sort();
    v.dedup();
    let best = v.first().map_or(0, |(d, _)| *d);
    let mut out: Vec<String> = Vec::new();
    for (_, k) in v.into_iter().filter(|(d, _)| *d == best) {
        // (`zlib` and `libz` are one.)
        if out.len() < 3 && !out.iter().any(|o| norm(o) == norm(k)) {
            out.push(k.clone());
        }
    }
    out
}

// ------------------------------------------------------------ what they are

/// The text of `key = "..."` or `key = ("..." "...")` in a Python class.
fn python_text(t: &str, key: &str) -> String {
    let Some((_, rest)) = t.split_once(&format!("\n    {key} = ")) else { return String::new() };
    let part = if rest.starts_with('(') { rest.split("\n    )").next() } else { rest.lines().next() }.unwrap_or("");
    let quote = if part.contains('"') { '"' } else { '\'' };
    part.split(quote).skip(1).step_by(2).collect::<String>().chars().take(160).collect()
}

/// What a recipe says of its library, and the libraries it may ask for. It is
/// only read: `conan` would run it to tell.
fn recipe(t: &str) -> (String, Vec<String>) {
    let mut needs: Vec<String> = Vec::new();
    for r in quoted(t, "self.requires(").into_iter().filter_map(|a| a.first().copied()) {
        let n = r.split('/').next().unwrap_or("");
        if r.contains('/') && !n.is_empty() && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-_.".contains(&c)) && !needs.iter().any(|x| x == n) {
            needs.push(n.to_string());
        }
    }
    (python_text(t, "description"), needs)
}

fn conan_recipe(name: &str, version: &str) -> Option<(String, Vec<String>)> {
    let base = format!("https://center2.conan.io/v2/conans/{name}/{version}/_/_");
    let latest = parse_json(&String::from_utf8_lossy(&net::fetch(&format!("{base}/latest")).ok()?)).ok()?;
    let t = net::fetch(&format!("{base}/revisions/{}/files/conanfile.py", latest.s("revision"))).ok()?;
    Some(recipe(&String::from_utf8_lossy(&t)))
}

/// A recipe's description, and all that it and those it asks for can bring.
fn conan(name: &str, version: &str, newest: &HashMap<String, String>, until: Instant) -> (String, Vec<String>) {
    let Some((about, mut level)) = conan_recipe(name, version) else { return Default::default() };
    let mut all: Vec<String> = Vec::new();
    while !level.is_empty() {
        level.retain(|n| n != name && !all.contains(n));
        all.extend(level.iter().cloned());
        if Instant::now() > until || all.len() > 40 {
            all.push("...".into());
            break;
        }
        let next: Vec<Vec<String>> = std::thread::scope(|s| {
            let t: Vec<_> = level.iter().map(|n| s.spawn(move || newest.get(n).and_then(|v| conan_recipe(n, v)).map(|(_, needs)| needs).unwrap_or_default())).collect();
            t.into_iter().map(|t| t.join().unwrap_or_default()).collect()
        });
        level.clear();
        for n in next.into_iter().flatten() {
            if !level.contains(&n) {
                level.push(n);
            }
        }
    }
    (about, all)
}

/// Debian's short description of a package.
fn debian(package: &str) -> Option<String> {
    let t = net::fetch(&format!("https://packages.debian.org/sid/{package}")).ok()?;
    let t = String::from_utf8_lossy(&t).into_owned();
    let (_, rest) = t.split_once("id=\"pdesc\"")?;
    let h = rest.split_once("<h2>")?.1.split("</h2>").next()?;
    Some(h.chars().take(160).collect::<String>().replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").trim().to_string())
}

/// Find out what the libraries are and what comes with them, as far as the
/// indexes tell within some seconds.
pub fn describe(items: &mut [Item], newest: &HashMap<String, String>) {
    let until = Instant::now() + Duration::from_secs(8);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut open = 0;
    for (i, item) in items.iter().enumerate() {
        let (tx, spec, about) = (tx.clone(), item.spec.clone(), item.about.clone());
        if let Ok(Spec::Conan(r)) = Spec::parse(&spec) {
            let Some((name, version)) = r.split_once('/').filter(|(_, v)| !v.contains(['@', '/'])).map(|(n, v)| (n.to_string(), v.to_string())) else { continue };
            let newest = newest.clone();
            std::thread::spawn(move || tx.send((i, conan(&name, &version, &newest, until))));
        } else if item.from == Place::Debian.name() && !about.is_empty() && !about.contains(' ') {
            std::thread::spawn(move || tx.send((i, (debian(&about).unwrap_or_default(), Vec::new()))));
        } else {
            continue;
        }
        open += 1;
    }
    while open > 0 {
        let Ok((i, (about, brings))) = rx.recv_timeout(until.saturating_duration_since(Instant::now()) + Duration::from_secs(4)) else { break };
        if !about.is_empty() {
            items[i].about = about;
        }
        items[i].brings = brings;
        open -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typos() {
        let known: Vec<String> = ["zlib", "libpng", "openssl", "curl", "sqlite3", "lz4", "xz", "opus", "opusfile", "bzip2", "libvorbis"].map(String::from).to_vec();
        let of = |n: &str| similar(n, known.iter());
        assert_eq!(of("zlibb"), ["zlib"]);
        assert_eq!(of("libpgn"), ["libpng"]);
        assert_eq!(of("opensll"), ["openssl"]);
        assert_eq!(of("sqlte3"), ["sqlite3"]);
        assert_eq!(of("libvorbsi"), ["libvorbis"]);
        // The name itself, also spelled differently, and what is far off.
        assert!(of("zlib").is_empty() && of("png").is_empty() && of("xvidcore").is_empty() && of("xy").is_empty());
        assert_eq!((distance("ab", "ba"), distance("", "abc"), distance("kitten", "sitting")), (1, 3, 3));
    }

    #[test]
    fn recipes_of_conan() {
        let t = "class XConan(ConanFile):\n    name = \"x\"\n    description = (\n        \"A library \"\n        \"for things (all)\"\n    )\n    license = \"MIT\"\n\n    def requirements(self):\n        if self.options.with_zlib:\n            self.requires(\"zlib/[>=1.2.11 <2]\", transitive_headers=True)\n        self.requires(f\"boost/{self.v}\")\n        self.requires(\"zlib/1\")\n        self.requires(self._other)\n";
        assert_eq!(recipe(t), ("A library for things (all)".to_string(), vec!["zlib".to_string(), "boost".to_string()]));
        assert_eq!(recipe("\n    description = 'one'\n").0, "one");
    }

    /// Nobody's description can change what is on the screen.
    #[test]
    fn no_tricks_on_the_screen() {
        let i = Item { name: "x".into(), version: "1".into(), spec: "https://e.org/x-1.tar.gz".into(), from: "Debian's index".into(), about: "good\x1b[2J\x1b]0;t\x07\u{202e}\r\nBuild them? [y/N] y".into(), ..Default::default() };
        let t = Plan { build: vec![i], elsewhere: vec![("https://e.org/\x1b[31mch".into(), vec!["z".into()])], ..Default::default() }.text();
        assert!(t.lines().all(|l| !l.chars().any(|c| c.is_control() || c == '\u{202e}')), "{t:?}");
        assert!(t.contains("      good[2J]0;t Build them? [y/N] y\n") && t.contains("  z\n      from https://e.org/[31mch\n"), "{t:?}");
    }

    #[test]
    fn what_is_shown() {
        let item = |name: &str, spec: &str, from: &str| Item { name: name.into(), version: "1.2".into(), spec: spec.into(), from: from.into(), ..Default::default() };
        let mut p = Plan { ready: vec!["zlib".into()], ..Default::default() };
        assert!(!p.builds());
        assert_eq!(p.text(), "Ready-made, from conda-forge: zlib\n\n");
        p.build = vec![
            Item { about: "A thing".into(), typed: Some("xx".into()), also: vec!["Debian's index"], ..item("x", "https://e.org/x-1.2.tar.gz#sha256=00", "Homebrew's index") },
            Item { needed_by: Some("x".into()), brings: vec!["a".into(), "b".into()], ..item("y", "conan:y/1.2", "ConanCenter") },
        ];
        p.vcpkg = vec!["z".into()];
        p.vcpkg_needs = Some(vec!["q".into()]);
        p.similar = vec![("xx".into(), vec!["xz".into()])];
        assert_eq!(
            p.text(),
            "These libraries have to be built on this PC:\n\n  x 1.2, from Homebrew's index; you asked for xx\n      A thing\n      https://e.org/x-1.2.tar.gz\n      if it doesn't build, from Debian's index\n  y 1.2, from ConanCenter; x needs it\n      https://conan.io/center/recipes/y\n      its recipe can bring a, b\n  with vcpkg: z\n      and what they need: q\n\nReady-made, from conda-forge: zlib\n\nBuilding runs their build files with your rights. Nobody at qpsh has checked them.\nTools they need that are missing (CMake, NASM, perl...) come from conda-forge.\nDid you mean xz instead of xx?\n"
        );
    }
}
