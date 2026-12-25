//! `diff` and `cmp`.
//!
//! `diff` follows GNU diffutils closely: the same equivalence-class /
//! discard-confusing-lines / Myers `compareseq` / `shift_boundaries`
//! pipeline, so hunks come out identical to GNU's in ambiguous cases too.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::common::{self, Applet, Getopt, HasArg, LongOpt, lo, HELP, VERSION_OPT};
use crate::time::{self, Zone};
use qcore::Ctx;

pub const APPLETS: &[(&str, Applet)] = &[("diff", diff), ("cmp", cmp)];

type Out<'a> = BufWriter<&'a mut dyn Write>;

// ---------------------------------------------------------------------------
// Fast hashing for line equivalence classes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        let r = chunks.remainder();
        if !r.is_empty() {
            let mut b = [0u8; 8];
            b[..r.len()].copy_from_slice(r);
            h = (h.rotate_left(5) ^ u64::from_le_bytes(b)).wrapping_mul(K);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    Normal,
    Unified,
    Context,
    SideBySide,
    Ed,
    Rcs,
}

/// White-space handling levels (ordered like GNU's).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Ws {
    None,
    TabExpansion,
    Trailing,
    TabAndTrailing,
    SpaceChange,
    AllSpace,
}

struct Opts {
    style: Style,
    context: usize,
    brief: bool,
    report_identical: bool,
    recursive: bool,
    new_file: bool,
    unidir_new_file: bool,
    ignore_case: bool,
    ws: Ws,
    ignore_blank: bool,
    ignore_re: Vec<qregex::Regex>,
    strip_cr: bool,
    text: bool,
    labels: Vec<String>,
    color: bool,
    width: usize,
    suppress_common: bool,
    left_column: bool,
    expand_tabs: bool,
    initial_tab: bool,
    suppress_blank_empty: bool,
    tabsize: usize,
    minimal: bool,
    speed_large: bool,
    function_re: Option<qregex::Regex>,
    excludes: Vec<String>,
    starting_file: Option<String>,
    switch_string: String,
    zone: Zone,
    horizon: usize,
}

const DIFF_SHORT: &str = "abBcC:dD:eEF:hiI:lL:nNpPqrsS:tTuU:vwW:x:X:yZ";

const L_COLOR: char = '\u{E100}';
const L_HORIZON: char = '\u{E101}';
const L_LEFTCOL: char = '\u{E102}';
const L_NORMAL: char = '\u{E103}';
const L_SPEED: char = '\u{E104}';
const L_STRIPCR: char = '\u{E105}';
const L_SUPBLANK: char = '\u{E106}';
const L_SUPCOMMON: char = '\u{E107}';
const L_TABSIZE: char = '\u{E108}';
const L_IGNORE: char = '\u{E109}';
const L_LABEL: char = '\u{E10A}';
const L_CONTEXT: char = '\u{E10B}';
const L_UNIFIED: char = '\u{E10C}';
const L_PALETTE: char = '\u{E10D}';

const DIFF_LONG: &[LongOpt] = &[
    lo("text", HasArg::No, 'a'),
    lo("ignore-space-change", HasArg::No, 'b'),
    lo("ignore-blank-lines", HasArg::No, 'B'),
    lo("context", HasArg::Opt, L_CONTEXT),
    lo("minimal", HasArg::No, 'd'),
    lo("ifdef", HasArg::Req, 'D'),
    lo("ed", HasArg::No, 'e'),
    lo("ignore-tab-expansion", HasArg::No, 'E'),
    lo("show-function-line", HasArg::Req, 'F'),
    lo("ignore-case", HasArg::No, 'i'),
    lo("ignore-matching-lines", HasArg::Req, 'I'),
    lo("paginate", HasArg::No, 'l'),
    lo("label", HasArg::Req, L_LABEL),
    lo("rcs", HasArg::No, 'n'),
    lo("new-file", HasArg::No, 'N'),
    lo("show-c-function", HasArg::No, 'p'),
    lo("unidirectional-new-file", HasArg::No, 'P'),
    lo("brief", HasArg::No, 'q'),
    lo("recursive", HasArg::No, 'r'),
    lo("report-identical-files", HasArg::No, 's'),
    lo("starting-file", HasArg::Req, 'S'),
    lo("expand-tabs", HasArg::No, 't'),
    lo("initial-tab", HasArg::No, 'T'),
    lo("unified", HasArg::Opt, L_UNIFIED),
    lo("ignore-all-space", HasArg::No, 'w'),
    lo("width", HasArg::Req, 'W'),
    lo("exclude", HasArg::Req, 'x'),
    lo("exclude-from", HasArg::Req, 'X'),
    lo("side-by-side", HasArg::No, 'y'),
    lo("ignore-trailing-space", HasArg::No, 'Z'),
    lo("color", HasArg::Opt, L_COLOR),
    lo("palette", HasArg::Req, L_PALETTE),
    lo("horizon-lines", HasArg::Req, L_HORIZON),
    lo("left-column", HasArg::No, L_LEFTCOL),
    lo("normal", HasArg::No, L_NORMAL),
    lo("speed-large-files", HasArg::No, L_SPEED),
    lo("strip-trailing-cr", HasArg::No, L_STRIPCR),
    lo("suppress-blank-empty", HasArg::No, L_SUPBLANK),
    lo("suppress-common-lines", HasArg::No, L_SUPCOMMON),
    lo("tabsize", HasArg::Req, L_TABSIZE),
    lo("ignore-file-name-case", HasArg::No, L_IGNORE),
    lo("no-ignore-file-name-case", HasArg::No, L_IGNORE),
    lo("no-dereference", HasArg::No, L_IGNORE),
];

const DIFF_USAGE: &str = "\
Usage: diff [OPTION]... FILES
Compare FILES line by line.

  -q, --brief                   report only when files differ
  -s, --report-identical-files  report when two files are the same
  -c, -C NUM, --context[=NUM]   output NUM (default 3) lines of copied context
  -u, -U NUM, --unified[=NUM]   output NUM (default 3) lines of unified context
  -e, --ed                      output an ed script
  -n, --rcs                     output an RCS format diff
  -y, --side-by-side            output in two columns
  -W, --width=NUM               output at most NUM (default 130) print columns
      --left-column             output only the left column of common lines
      --suppress-common-lines   do not output common lines
  -p, --show-c-function         show which C function each change is in
  -F, --show-function-line=RE   show the most recent line matching RE
      --label LABEL             use LABEL instead of file name and timestamp
  -t, --expand-tabs             expand tabs to spaces in output
  -T, --initial-tab             make tabs line up by prepending a tab
      --tabsize=NUM             tab stops every NUM (default 8) print columns
      --suppress-blank-empty    suppress space or tab before empty output lines
  -r, --recursive               recursively compare any subdirectories found
  -N, --new-file                treat absent files as empty
      --unidirectional-new-file treat absent first files as empty
  -S, --starting-file=FILE      start with FILE when comparing directories
  -x, --exclude=PAT             exclude files that match PAT
  -X, --exclude-from=FILE       exclude files that match any pattern in FILE
  -i, --ignore-case             ignore case differences in file contents
  -E, --ignore-tab-expansion    ignore changes due to tab expansion
  -Z, --ignore-trailing-space   ignore white space at line end
  -b, --ignore-space-change     ignore changes in the amount of white space
  -w, --ignore-all-space        ignore all white space
  -B, --ignore-blank-lines      ignore changes where lines are all blank
  -I, --ignore-matching-lines=RE  ignore changes where all lines match RE
      --strip-trailing-cr       strip trailing carriage return on input
  -a, --text                    treat all files as text
  -d, --minimal                 try hard to find a smaller set of changes
      --speed-large-files       assume large files and many scattered changes
      --color[=WHEN]            color output; WHEN is 'never', 'always', or 'auto'
      --help                    display this help and exit
  -v, --version                 output version information and exit

FILES are 'FILE1 FILE2' or 'DIR1 DIR2' or 'DIR FILE' or 'FILE DIR'.
Exit status is 0 if inputs are the same, 1 if different, 2 if trouble.
";

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%^".contains(&b)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Rebuild GNU's `switch_string`: the option words of the command line.
fn switch_string(args: &[String]) -> String {
    let mut s = String::new();
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            break;
        }
        if a.starts_with("--") {
            s.push(' ');
            s.push_str(&shell_quote(a));
            let name = a[2..].split('=').next().unwrap_or("");
            if !a.contains('=') {
                let cands: Vec<&LongOpt> = DIFF_LONG.iter().filter(|o| o.name.starts_with(name)).collect();
                let exact = DIFF_LONG.iter().find(|o| o.name == name);
                let o = exact.or(if cands.len() == 1 { Some(cands[0]) } else { None });
                if let Some(o) = o {
                    if o.has_arg == HasArg::Req && i + 1 < args.len() {
                        i += 1;
                        s.push(' ');
                        s.push_str(&shell_quote(&args[i]));
                    }
                }
            }
        } else if a.starts_with('-') && a.len() > 1 {
            s.push(' ');
            s.push_str(&shell_quote(a));
            // Does the cluster end with an option needing a separate argument?
            let mut chars = a[1..].char_indices();
            while let Some((k, c)) = chars.next() {
                if let Some(p) = DIFF_SHORT.find(c) {
                    if DIFF_SHORT[p + c.len_utf8()..].starts_with(':') {
                        if k + 1 + c.len_utf8() >= a.len() && i + 1 < args.len() {
                            i += 1;
                            s.push(' ');
                            s.push_str(&shell_quote(&args[i]));
                        }
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    s
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

struct Lines<'a> {
    data: &'a [u8],
    /// Line start offsets plus a final sentinel (= data.len()).
    ls: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut ls = Vec::with_capacity(data.len() / 40 + 2);
        let mut s = 0;
        while s < data.len() {
            ls.push(s);
            match common::memchr(b'\n', &data[s..]) {
                Some(k) => s += k + 1,
                None => s = data.len(),
            }
        }
        ls.push(data.len());
        Lines { data, ls }
    }
    #[inline]
    fn n(&self) -> usize {
        self.ls.len() - 1
    }
    #[inline]
    fn raw(&self, i: usize) -> &'a [u8] {
        &self.data[self.ls[i]..self.ls[i + 1]]
    }
    #[inline]
    fn text(&self, i: usize) -> &'a [u8] {
        let r = self.raw(i);
        if r.last() == Some(&b'\n') { &r[..r.len() - 1] } else { r }
    }
    #[inline]
    fn has_nl(&self, i: usize) -> bool {
        self.raw(i).last() == Some(&b'\n')
    }
}

#[inline]
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

fn normalize(line: &[u8], o: &Opts, out: &mut Vec<u8>) {
    let fold = |c: u8| if o.ignore_case { c.to_ascii_lowercase() } else { c };
    match o.ws {
        Ws::AllSpace => {
            for &c in line {
                if !is_space(c) {
                    out.push(fold(c));
                }
            }
        }
        Ws::SpaceChange => {
            let mut i = 0;
            while i < line.len() {
                let c = line[i];
                if is_space(c) {
                    while i < line.len() && is_space(line[i]) {
                        i += 1;
                    }
                    if i == line.len() {
                        break;
                    }
                    out.push(b' ');
                    continue;
                }
                out.push(fold(c));
                i += 1;
            }
        }
        Ws::None | Ws::TabExpansion | Ws::Trailing | Ws::TabAndTrailing => {
            let mut l = line;
            if matches!(o.ws, Ws::Trailing | Ws::TabAndTrailing) {
                while let Some(&c) = l.last() {
                    if is_space(c) {
                        l = &l[..l.len() - 1];
                    } else {
                        break;
                    }
                }
            }
            if matches!(o.ws, Ws::TabExpansion | Ws::TabAndTrailing) {
                let mut col = 0usize;
                for &c in l {
                    if c == b'\t' {
                        let n = o.tabsize - col % o.tabsize;
                        out.extend(std::iter::repeat_n(b' ', n));
                        col += n;
                    } else {
                        out.push(fold(c));
                        col += 1;
                    }
                }
            } else {
                out.extend(l.iter().map(|&c| fold(c)));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Myers compareseq (port of gnulib diffseq.h)
// ---------------------------------------------------------------------------

const SNAKE_LIMIT: isize = 20;

struct Part {
    xmid: isize,
    ymid: isize,
    lo_minimal: bool,
    hi_minimal: bool,
}

struct Seq<'a> {
    xv: &'a [u32],
    yv: &'a [u32],
    fd: Vec<isize>,
    bd: Vec<isize>,
    off: isize,
    heuristic: bool,
    too_expensive: isize,
}

impl Seq<'_> {
    #[inline(always)]
    fn eq(&self, x: isize, y: isize) -> bool {
        self.xv[x as usize] == self.yv[y as usize]
    }
    #[inline(always)]
    fn f(&self, d: isize) -> isize {
        self.fd[(d + self.off) as usize]
    }
    #[inline(always)]
    fn b(&self, d: isize) -> isize {
        self.bd[(d + self.off) as usize]
    }
    #[inline(always)]
    fn setf(&mut self, d: isize, v: isize) {
        let o = self.off;
        self.fd[(d + o) as usize] = v;
    }
    #[inline(always)]
    fn setb(&mut self, d: isize, v: isize) {
        let o = self.off;
        self.bd[(d + o) as usize] = v;
    }

    fn diag(&mut self, xoff: isize, xlim: isize, yoff: isize, ylim: isize, find_minimal: bool) -> Part {
        let dmin = xoff - ylim;
        let dmax = xlim - yoff;
        let fmid = xoff - yoff;
        let bmid = xlim - ylim;
        let (mut fmin, mut fmax, mut bmin, mut bmax) = (fmid, fmid, bmid, bmid);
        let odd = (fmid - bmid) & 1 != 0;
        self.setf(fmid, xoff);
        self.setb(bmid, xlim);
        let mut c: isize = 1;
        loop {
            let mut big_snake = false;
            if fmin > dmin {
                fmin -= 1;
                self.setf(fmin - 1, -1);
            } else {
                fmin += 1;
            }
            if fmax < dmax {
                fmax += 1;
                self.setf(fmax + 1, -1);
            } else {
                fmax -= 1;
            }
            let mut d = fmax;
            while d >= fmin {
                let tlo = self.f(d - 1);
                let thi = self.f(d + 1);
                let x0 = if tlo < thi { thi } else { tlo + 1 };
                let mut x = x0;
                let mut y = x0 - d;
                while x < xlim && y < ylim && self.eq(x, y) {
                    x += 1;
                    y += 1;
                }
                if x - x0 > SNAKE_LIMIT {
                    big_snake = true;
                }
                self.setf(d, x);
                if odd && bmin <= d && d <= bmax && self.b(d) <= x {
                    return Part { xmid: x, ymid: y, lo_minimal: true, hi_minimal: true };
                }
                d -= 2;
            }
            if bmin > dmin {
                bmin -= 1;
                self.setb(bmin - 1, isize::MAX);
            } else {
                bmin += 1;
            }
            if bmax < dmax {
                bmax += 1;
                self.setb(bmax + 1, isize::MAX);
            } else {
                bmax -= 1;
            }
            let mut d = bmax;
            while d >= bmin {
                let tlo = self.b(d - 1);
                let thi = self.b(d + 1);
                let x0 = if tlo < thi { tlo } else { thi - 1 };
                let mut x = x0;
                let mut y = x0 - d;
                while xoff < x && yoff < y && self.eq(x - 1, y - 1) {
                    x -= 1;
                    y -= 1;
                }
                if x0 - x > SNAKE_LIMIT {
                    big_snake = true;
                }
                self.setb(d, x);
                if !odd && fmin <= d && d <= fmax && x <= self.f(d) {
                    return Part { xmid: x, ymid: y, lo_minimal: true, hi_minimal: true };
                }
                d -= 2;
            }
            if find_minimal {
                c += 1;
                continue;
            }
            if 200 < c && big_snake && self.heuristic {
                let mut best = 0;
                let mut part = Part { xmid: 0, ymid: 0, lo_minimal: true, hi_minimal: false };
                let mut d = fmax;
                while d >= fmin {
                    let dd = d - fmid;
                    let x = self.f(d);
                    let y = x - d;
                    let v = (x - xoff) * 2 - dd;
                    if v > 12 * (c + dd.abs())
                        && v > best
                        && xoff + SNAKE_LIMIT <= x
                        && x < xlim
                        && yoff + SNAKE_LIMIT <= y
                        && y < ylim
                    {
                        let mut k = 1;
                        while self.eq(x - k, y - k) {
                            if k == SNAKE_LIMIT {
                                best = v;
                                part.xmid = x;
                                part.ymid = y;
                                break;
                            }
                            k += 1;
                        }
                    }
                    d -= 2;
                }
                if best > 0 {
                    return part;
                }
                best = 0;
                let mut part = Part { xmid: 0, ymid: 0, lo_minimal: false, hi_minimal: true };
                let mut d = bmax;
                while d >= bmin {
                    let dd = d - bmid;
                    let x = self.b(d);
                    let y = x - d;
                    let v = (xlim - x) * 2 + dd;
                    if v > 12 * (c + dd.abs())
                        && v > best
                        && xoff < x
                        && x <= xlim - SNAKE_LIMIT
                        && yoff < y
                        && y <= ylim - SNAKE_LIMIT
                    {
                        let mut k = 0;
                        while self.eq(x + k, y + k) {
                            if k == SNAKE_LIMIT - 1 {
                                best = v;
                                part.xmid = x;
                                part.ymid = y;
                                break;
                            }
                            k += 1;
                        }
                    }
                    d -= 2;
                }
                if best > 0 {
                    return part;
                }
            }
            if c >= self.too_expensive {
                let mut fxybest = -1isize;
                let mut fxbest = 0isize;
                let mut d = fmax;
                while d >= fmin {
                    let mut x = self.f(d).min(xlim);
                    let mut y = x - d;
                    if ylim < y {
                        x = ylim + d;
                        y = ylim;
                    }
                    if fxybest < x + y {
                        fxybest = x + y;
                        fxbest = x;
                    }
                    d -= 2;
                }
                let mut bxybest = isize::MAX;
                let mut bxbest = 0isize;
                let mut d = bmax;
                while d >= bmin {
                    let mut x = xoff.max(self.b(d));
                    let mut y = x - d;
                    if y < yoff {
                        x = yoff + d;
                        y = yoff;
                    }
                    if x + y < bxybest {
                        bxybest = x + y;
                        bxbest = x;
                    }
                    d -= 2;
                }
                return if (xlim + ylim) - bxybest < fxybest - (xoff + yoff) {
                    Part { xmid: fxbest, ymid: fxybest - fxbest, lo_minimal: true, hi_minimal: false }
                } else {
                    Part { xmid: bxbest, ymid: bxybest - bxbest, lo_minimal: false, hi_minimal: true }
                };
            }
            c += 1;
        }
    }

    /// Returns false if interrupted.
    fn compareseq(&mut self, minimal: bool, del: &mut [bool], ins: &mut [bool]) -> bool {
        let mut stack = vec![(0isize, self.xv.len() as isize, 0isize, self.yv.len() as isize, minimal)];
        let mut iter = 0u32;
        while let Some((mut xoff, mut xlim, mut yoff, mut ylim, min)) = stack.pop() {
            iter = iter.wrapping_add(1);
            if iter % 1024 == 0 && qcore::interrupted() {
                return false;
            }
            while xoff < xlim && yoff < ylim && self.eq(xoff, yoff) {
                xoff += 1;
                yoff += 1;
            }
            while xoff < xlim && yoff < ylim && self.eq(xlim - 1, ylim - 1) {
                xlim -= 1;
                ylim -= 1;
            }
            if xoff == xlim {
                for y in yoff..ylim {
                    ins[y as usize] = true;
                }
                continue;
            }
            if yoff == ylim {
                for x in xoff..xlim {
                    del[x as usize] = true;
                }
                continue;
            }
            let p = self.diag(xoff, xlim, yoff, ylim, min);
            stack.push((p.xmid, xlim, p.ymid, ylim, p.hi_minimal));
            stack.push((xoff, p.xmid, yoff, p.ymid, p.lo_minimal));
        }
        true
    }
}

/// GNU `discard_confusing_lines`: returns (undiscarded classes, real
/// indexes) for each file and marks discarded lines as changed.
fn discard_confusing(
    equivs: [&[u32]; 2],
    nclasses: usize,
    minimal: bool,
    changed: [&mut [bool]; 2],
) -> [(Vec<u32>, Vec<usize>); 2] {
    let mut counts = [vec![0usize; nclasses], vec![0usize; nclasses]];
    for f in 0..2 {
        for &e in equivs[f] {
            counts[f][e as usize] += 1;
        }
    }
    let mut discards: [Vec<u8>; 2] = [vec![0; equivs[0].len()], vec![0; equivs[1].len()]];
    for f in 0..2 {
        let end = equivs[f].len();
        let other = &counts[1 - f];
        let mut many = 5usize;
        let mut tem = end / 64;
        loop {
            tem >>= 2;
            if tem == 0 {
                break;
            }
            many *= 2;
        }
        for i in 0..end {
            let e = equivs[f][i];
            if e == 0 {
                continue;
            }
            let nmatch = other[e as usize];
            if nmatch == 0 {
                discards[f][i] = 1;
            } else if nmatch > many {
                discards[f][i] = 2;
            }
        }
    }
    for disc in discards.iter_mut() {
        let end = disc.len();
        let mut i = 0usize;
        while i < end {
            if disc[i] == 2 {
                disc[i] = 0;
            } else if disc[i] != 0 {
                let mut j = i;
                let mut provisional = 0usize;
                while j < end {
                    if disc[j] == 0 {
                        break;
                    }
                    if disc[j] == 2 {
                        provisional += 1;
                    }
                    j += 1;
                }
                while j > i && disc[j - 1] == 2 {
                    j -= 1;
                    disc[j] = 0;
                    provisional -= 1;
                }
                let length = j - i;
                if provisional * 4 > length {
                    while j > i {
                        j -= 1;
                        if disc[j] == 2 {
                            disc[j] = 0;
                        }
                    }
                } else {
                    let mut minimum = 1usize;
                    let mut tem = length >> 2;
                    loop {
                        tem >>= 2;
                        if tem == 0 {
                            break;
                        }
                        minimum <<= 1;
                    }
                    minimum += 1;
                    let mut consec = 0usize;
                    let mut jj: isize = 0;
                    while (jj as usize) < length {
                        let k = i + jj as usize;
                        if disc[k] != 2 {
                            consec = 0;
                        } else {
                            consec += 1;
                            if minimum == consec {
                                jj -= consec as isize;
                            } else if minimum < consec {
                                disc[k] = 0;
                            }
                        }
                        jj += 1;
                    }
                    let mut consec = 0usize;
                    for jj in 0..length {
                        let k = i + jj;
                        if jj >= 8 && disc[k] == 1 {
                            break;
                        }
                        if disc[k] == 2 {
                            consec = 0;
                            disc[k] = 0;
                        } else if disc[k] == 0 {
                            consec = 0;
                        } else {
                            consec += 1;
                        }
                        if consec == 3 {
                            break;
                        }
                    }
                    i += length - 1;
                    let mut consec = 0usize;
                    for jj in 0..length {
                        let k = i - jj;
                        if jj >= 8 && disc[k] == 1 {
                            break;
                        }
                        if disc[k] == 2 {
                            consec = 0;
                            disc[k] = 0;
                        } else if disc[k] == 0 {
                            consec = 0;
                        } else {
                            consec += 1;
                        }
                        if consec == 3 {
                            break;
                        }
                    }
                }
            }
            i += 1;
        }
    }
    let [c0, c1] = changed;
    let chs = [c0, c1];
    let mut res: [(Vec<u32>, Vec<usize>); 2] = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
    for f in 0..2 {
        let eq = equivs[f];
        let (und, real) = &mut res[f];
        und.reserve(eq.len());
        real.reserve(eq.len());
        for i in 0..eq.len() {
            if minimal || discards[f][i] == 0 {
                und.push(eq[i]);
                real.push(i);
            } else {
                chs[f][i + 1] = true;
            }
        }
    }
    res
}

/// GNU `shift_boundaries`. `changed` arrays carry a false sentinel at
/// index 0 and at the end (GNU index i ↔ our index i+1).
fn shift_boundaries(c0: &mut [bool], c1: &mut [bool], e0: &[u32], e1: &[u32]) {
    for f in 0..2 {
        let (ch, oth, eq): (&mut [bool], &[bool], &[u32]) = if f == 0 { (&mut *c0, &*c1, e0) } else { (&mut *c1, &*c0, e1) };
        // Accessors with GNU indexing.
        macro_rules! c {
            ($i:expr) => {
                ch[($i + 1) as usize]
            };
        }
        macro_rules! o {
            ($j:expr) => {
                oth[($j + 1) as usize]
            };
        }
        let i_end = eq.len() as isize;
        let mut i: isize = 0;
        let mut j: isize = 0;
        loop {
            while i < i_end && !c!(i) {
                loop {
                    let v = o!(j);
                    j += 1;
                    if !v {
                        break;
                    }
                }
                i += 1;
            }
            if i == i_end {
                break;
            }
            let mut start = i;
            loop {
                i += 1;
                if !c!(i) {
                    break;
                }
            }
            while o!(j) {
                j += 1;
            }
            let mut corresponding;
            loop {
                let runlength = i - start;
                while start > 0 && eq[(start - 1) as usize] == eq[(i - 1) as usize] {
                    start -= 1;
                    c!(start) = true;
                    i -= 1;
                    c!(i) = false;
                    while c!(start - 1) {
                        start -= 1;
                    }
                    loop {
                        j -= 1;
                        if !o!(j) {
                            break;
                        }
                    }
                }
                corresponding = if o!(j - 1) { i } else { i_end };
                while i != i_end && eq[start as usize] == eq[i as usize] {
                    c!(start) = false;
                    start += 1;
                    c!(i) = true;
                    i += 1;
                    while c!(i) {
                        i += 1;
                    }
                    loop {
                        j += 1;
                        if !o!(j) {
                            break;
                        }
                        corresponding = i;
                    }
                }
                if runlength == i - start {
                    break;
                }
            }
            while corresponding < i {
                start -= 1;
                c!(start) = true;
                i -= 1;
                c!(i) = false;
                loop {
                    j -= 1;
                    if !o!(j) {
                        break;
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    line0: usize,
    line1: usize,
    deleted: usize,
    inserted: usize,
    ignore: bool,
}

/// Compute the edit script between two files. None if interrupted.
fn compute_script(a: &Lines, b: &Lines, o: &Opts) -> Option<Vec<Change>> {
    let (n0, n1) = (a.n(), b.n());
    // Identical prefix / suffix (raw bytes, newline included).
    let mut p = 0;
    while p < n0 && p < n1 && a.raw(p) == b.raw(p) {
        p += 1;
    }
    let mut s = 0;
    while s < n0 - p && s < n1 - p && a.raw(n0 - 1 - s) == b.raw(n1 - 1 - s) {
        s += 1;
    }
    let h = o.horizon;
    let lo = p - h.min(p);
    let hi0 = n0 - s + h.min(s);
    let hi1 = n1 - s + h.min(s);
    let (m0, m1) = (hi0 - lo, hi1 - lo);

    // Equivalence classes.
    let need_norm = o.ignore_case || o.ws != Ws::None;
    let incomplete_distinct = o.ws < Ws::Trailing;
    let mut arena: Vec<u8> = Vec::new();
    let mut ranges: [Vec<(usize, usize)>; 2] = [Vec::new(), Vec::new()];
    if need_norm {
        for (f, (l, lo_, hi_)) in [(a, lo, hi0), (b, lo, hi1)].into_iter().enumerate() {
            ranges[f].reserve(hi_ - lo_);
            for i in lo_..hi_ {
                let st = arena.len();
                normalize(l.text(i), o, &mut arena);
                ranges[f].push((st, arena.len()));
            }
        }
    }
    let mut map: FastMap<(&[u8], bool), u32> = FastMap::default();
    map.reserve(m0 + m1);
    let mut next_class = 1u32;
    let mut equivs: [Vec<u32>; 2] = [Vec::with_capacity(m0), Vec::with_capacity(m1)];
    for (f, (l, lo_, hi_)) in [(a, lo, hi0), (b, lo, hi1)].into_iter().enumerate() {
        let n = l.n();
        for i in lo_..hi_ {
            let key: &[u8] = if need_norm {
                let (st, en) = ranges[f][i - lo_];
                &arena[st..en]
            } else {
                l.text(i)
            };
            let inc = incomplete_distinct && i + 1 == n && !l.has_nl(i);
            let id = *map.entry((key, inc)).or_insert_with(|| {
                let c = next_class;
                next_class += 1;
                c
            });
            equivs[f].push(id);
        }
    }
    drop(map);
    let mut ch0 = vec![false; m0 + 2];
    let mut ch1 = vec![false; m1 + 2];
    let [(u0, r0), (u1, r1)] = discard_confusing(
        [&equivs[0], &equivs[1]],
        next_class as usize,
        o.minimal,
        [&mut ch0[..], &mut ch1[..]],
    );
    let diags = u0.len() + u1.len() + 3;
    let mut te: isize = 1;
    let mut dd = diags;
    while dd != 0 {
        te <<= 1;
        dd >>= 2;
    }
    let mut seq = Seq {
        xv: &u0,
        yv: &u1,
        fd: vec![0; diags],
        bd: vec![0; diags],
        off: u1.len() as isize + 1,
        heuristic: o.speed_large,
        too_expensive: te.max(4096),
    };
    let mut del = vec![false; u0.len()];
    let mut ins = vec![false; u1.len()];
    if !seq.compareseq(o.minimal, &mut del, &mut ins) {
        return None;
    }
    for (k, &d) in del.iter().enumerate() {
        if d {
            ch0[r0[k] + 1] = true;
        }
    }
    for (k, &d) in ins.iter().enumerate() {
        if d {
            ch1[r1[k] + 1] = true;
        }
    }
    shift_boundaries(&mut ch0, &mut ch1, &equivs[0], &equivs[1]);

    // Build the script.
    let mut script = Vec::new();
    let (mut i0, mut i1) = (0usize, 0usize);
    while i0 < m0 || i1 < m1 {
        if ch0[i0 + 1] || ch1[i1 + 1] {
            let (s0, s1) = (i0, i1);
            while ch0[i0 + 1] {
                i0 += 1;
            }
            while ch1[i1 + 1] {
                i1 += 1;
            }
            script.push(Change { line0: s0 + lo, line1: s1 + lo, deleted: i0 - s0, inserted: i1 - s1, ignore: false });
        }
        i0 += 1;
        i1 += 1;
    }
    if o.ignore_blank || !o.ignore_re.is_empty() {
        let skip_ws = o.ignore_blank && o.ws >= Ws::Trailing;
        let trivial = |t: &[u8]| -> bool {
            (o.ignore_blank && (t.is_empty() || (skip_ws && t.iter().all(|&c| is_space(c)))))
                || o.ignore_re.iter().any(|r| r.is_match(t))
        };
        for c in script.iter_mut() {
            c.ignore = (c.line0..c.line0 + c.deleted).all(|i| trivial(a.text(i)))
                && (c.line1..c.line1 + c.inserted).all(|i| trivial(b.text(i)));
        }
    }
    Some(script)
}

/// GNU `find_hunk` grouping: [start, end) index ranges into the script.
fn group_hunks(script: &[Change], context: usize) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    let mut i = 0;
    while i < script.len() {
        let start = i;
        while i + 1 < script.len() {
            let top0 = script[i].line0 + script[i].deleted;
            let next = &script[i + 1];
            let thresh = if next.ignore { context } else { 2 * context + 1 };
            if next.line0 - top0 < thresh {
                i += 1;
            } else {
                break;
            }
        }
        v.push((start, i + 1));
        i += 1;
    }
    v
}

const OLD: u8 = 1;
const NEW: u8 = 2;

/// GNU `analyze_hunk`: (first0, last0, first1, last1, changes).
fn analyze(h: &[Change]) -> (isize, isize, isize, isize, u8) {
    let first0 = h[0].line0 as isize;
    let first1 = h[0].line1 as isize;
    let last = h[h.len() - 1];
    let last0 = last.line0 as isize + last.deleted as isize - 1;
    let last1 = last.line1 as isize + last.inserted as isize - 1;
    if h.iter().all(|c| c.ignore) {
        return (first0, last0, first1, last1, 0);
    }
    let del: usize = h.iter().map(|c| c.deleted).sum();
    let ins: usize = h.iter().map(|c| c.inserted).sum();
    let ch = if del > 0 { OLD } else { 0 } | if ins > 0 { NEW } else { 0 };
    (first0, last0, first1, last1, ch)
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cc {
    Reset,
    Header,
    Add,
    Del,
    LineNum,
}

struct Color {
    on: bool,
    last: Cc,
}

impl Color {
    #[inline]
    fn set(&mut self, w: &mut Out, c: Cc) -> io::Result<()> {
        if self.on && self.last != c {
            let code = match c {
                Cc::Reset => "0",
                Cc::Header => "1",
                Cc::Add => "32",
                Cc::Del => "31",
                Cc::LineNum => "36",
            };
            w.write_all(b"\x1b[")?;
            w.write_all(code.as_bytes())?;
            w.write_all(b"m")?;
            self.last = c;
        }
        Ok(())
    }
}

/// Print one line: color, lead (flag), text, reset, newline or the
/// "No newline" marker.
fn put_line(w: &mut Out, color: &mut Color, cc: Cc, lead: &[u8], raw: &[u8]) -> io::Result<()> {
    color.set(w, cc)?;
    w.write_all(lead)?;
    let has_nl = raw.last() == Some(&b'\n');
    w.write_all(if has_nl { &raw[..raw.len() - 1] } else { raw })?;
    color.set(w, Cc::Reset)?;
    if has_nl {
        w.write_all(b"\n")
    } else {
        w.write_all(b"\n\\ No newline at end of file\n")
    }
}

/// Lead for a flagged line (`"< "`, `"! "`, `"<\t"` ...), honouring
/// --initial-tab and --suppress-blank-empty.
fn flag_lead(o: &Opts, flag: u8, raw: &[u8]) -> Vec<u8> {
    let empty = raw.is_empty() || raw[0] == b'\n';
    if o.suppress_blank_empty && empty {
        if flag == b' ' { Vec::new() } else { vec![flag] }
    } else {
        vec![flag, if o.initial_tab { b'\t' } else { b' ' }]
    }
}

/// Unified lead: flag char, plus tab with -T.
fn uni_lead(o: &Opts, flag: u8, raw: &[u8]) -> Vec<u8> {
    let empty = raw.is_empty() || raw[0] == b'\n';
    if flag == b' ' {
        if o.suppress_blank_empty && empty {
            Vec::new()
        } else if o.initial_tab {
            vec![b'\t']
        } else {
            vec![b' ']
        }
    } else if o.initial_tab && !(o.suppress_blank_empty && empty) {
        vec![flag, b'\t']
    } else {
        vec![flag]
    }
}

struct FnFinder<'r> {
    re: Option<&'r qregex::Regex>,
    last_search: usize,
    last_match: Option<usize>,
}

impl FnFinder<'_> {
    fn find<'a>(&mut self, l: &Lines<'a>, linenum: usize) -> Option<&'a [u8]> {
        let re = self.re?;
        let last = self.last_search;
        self.last_search = linenum;
        let mut i = linenum;
        while i > last {
            i -= 1;
            if re.is_match(l.text(i)) {
                self.last_match = Some(i);
                return Some(l.raw(i));
            }
        }
        self.last_match.map(|m| l.raw(m))
    }
}

fn put_function(w: &mut Out, f: &[u8]) -> io::Result<()> {
    w.write_all(b" ")?;
    let mut i = 0;
    while i < f.len() && is_space(f[i]) && f[i] != b'\n' {
        i += 1;
    }
    let mut j = i;
    while j < f.len() && j < i + 40 && f[j] != b'\n' {
        j += 1;
    }
    while i < j && is_space(f[j - 1]) {
        j -= 1;
    }
    w.write_all(&f[i..j])
}

fn uni_range(w: &mut Out, a: isize, b: isize) -> io::Result<()> {
    let (ta, tb) = (a + 1, b + 1);
    if tb <= ta {
        if tb < ta { write!(w, "{tb},0") } else { write!(w, "{tb}") }
    } else {
        write!(w, "{},{}", ta, tb - ta + 1)
    }
}

fn ctx_range(w: &mut Out, a: isize, b: isize) -> io::Result<()> {
    let (ta, tb) = (a + 1, b + 1);
    if tb <= ta { write!(w, "{tb}") } else { write!(w, "{ta},{tb}") }
}

fn num_range(w: &mut Out, a: isize, b: isize) -> io::Result<()> {
    let (ta, tb) = (a + 1, b + 1);
    if tb > ta { write!(w, "{ta},{tb}") } else { write!(w, "{tb}") }
}

struct Pair<'a, 'r> {
    a: &'a Lines<'a>,
    b: &'a Lines<'a>,
    o: &'r Opts,
    script: &'a [Change],
    ff: FnFinder<'r>,
}

impl Pair<'_, '_> {
    fn context_bounds(&self, f0: isize, l0: isize, f1: isize, l1: isize) -> (isize, isize, isize, isize) {
        let c = self.o.context as isize;
        let (n0, n1) = (self.a.n() as isize, self.b.n() as isize);
        let first0 = (f0 - c).max(0);
        let first1 = (f1 - c).max(0);
        let last0 = if l0 < n0 - c { l0 + c } else { n0 - 1 };
        let last1 = if l1 < n1 - c { l1 + c } else { n1 - 1 };
        (first0, last0, first1, last1)
    }

    fn unified(&mut self, w: &mut Out, color: &mut Color) -> io::Result<()> {
        for (s, e) in group_hunks(self.script, self.o.context) {
            let h = &self.script[s..e];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            let (first0, last0, first1, last1) = self.context_bounds(f0, l0, f1, l1);
            let func = self.ff.find(self.a, first0 as usize);
            color.set(w, Cc::LineNum)?;
            w.write_all(b"@@ -")?;
            uni_range(w, first0, last0)?;
            w.write_all(b" +")?;
            uni_range(w, first1, last1)?;
            w.write_all(b" @@")?;
            color.set(w, Cc::Reset)?;
            if let Some(f) = func {
                put_function(w, f)?;
            }
            w.write_all(b"\n")?;
            let mut next = 0usize;
            let (mut i, mut j) = (first0, first1);
            while i <= last0 || j <= last1 {
                if next >= h.len() || i < h[next].line0 as isize {
                    let raw = self.a.raw(i as usize);
                    put_line(w, color, Cc::Reset, &uni_lead(self.o, b' ', raw), raw)?;
                    i += 1;
                    j += 1;
                } else {
                    let c = h[next];
                    for _ in 0..c.deleted {
                        let raw = self.a.raw(i as usize);
                        put_line(w, color, Cc::Del, &uni_lead(self.o, b'-', raw), raw)?;
                        i += 1;
                    }
                    for _ in 0..c.inserted {
                        let raw = self.b.raw(j as usize);
                        put_line(w, color, Cc::Add, &uni_lead(self.o, b'+', raw), raw)?;
                        j += 1;
                    }
                    next += 1;
                }
            }
        }
        Ok(())
    }

    fn context(&mut self, w: &mut Out, color: &mut Color) -> io::Result<()> {
        for (s, e) in group_hunks(self.script, self.o.context) {
            let h = &self.script[s..e];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            let (first0, last0, first1, last1) = self.context_bounds(f0, l0, f1, l1);
            let func = self.ff.find(self.a, first0 as usize);
            w.write_all(b"***************")?;
            if let Some(f) = func {
                put_function(w, f)?;
            }
            w.write_all(b"\n")?;
            color.set(w, Cc::LineNum)?;
            w.write_all(b"*** ")?;
            ctx_range(w, first0, last0)?;
            w.write_all(b" ****")?;
            color.set(w, Cc::Reset)?;
            w.write_all(b"\n")?;
            if ch & OLD != 0 {
                let mut next = 0usize;
                for i in first0..=last0 {
                    let iu = i as usize;
                    while next < h.len() && h[next].line0 + h[next].deleted <= iu {
                        next += 1;
                    }
                    let mut flag = b' ';
                    if next < h.len() && h[next].line0 <= iu {
                        flag = if h[next].inserted > 0 { b'!' } else { b'-' };
                    }
                    let raw = self.a.raw(iu);
                    put_line(w, color, Cc::Del, &flag_lead(self.o, flag, raw), raw)?;
                }
            }
            color.set(w, Cc::LineNum)?;
            w.write_all(b"--- ")?;
            ctx_range(w, first1, last1)?;
            w.write_all(b" ----")?;
            color.set(w, Cc::Reset)?;
            w.write_all(b"\n")?;
            if ch & NEW != 0 {
                let mut next = 0usize;
                for i in first1..=last1 {
                    let iu = i as usize;
                    while next < h.len() && h[next].line1 + h[next].inserted <= iu {
                        next += 1;
                    }
                    let mut flag = b' ';
                    if next < h.len() && h[next].line1 <= iu {
                        flag = if h[next].deleted > 0 { b'!' } else { b'+' };
                    }
                    let raw = self.b.raw(iu);
                    put_line(w, color, Cc::Add, &flag_lead(self.o, flag, raw), raw)?;
                }
            }
        }
        Ok(())
    }

    fn normal(&mut self, w: &mut Out, color: &mut Color) -> io::Result<()> {
        for k in 0..self.script.len() {
            let h = &self.script[k..k + 1];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            color.set(w, Cc::LineNum)?;
            num_range(w, f0, l0)?;
            w.write_all(&[b" dac"[ch as usize]])?;
            num_range(w, f1, l1)?;
            color.set(w, Cc::Reset)?;
            w.write_all(b"\n")?;
            if ch & OLD != 0 {
                for i in f0..=l0 {
                    let raw = self.a.raw(i as usize);
                    put_line(w, color, Cc::Del, &flag_lead(self.o, b'<', raw), raw)?;
                }
            }
            if ch == OLD | NEW {
                w.write_all(b"---\n")?;
            }
            if ch & NEW != 0 {
                for i in f1..=l1 {
                    let raw = self.b.raw(i as usize);
                    put_line(w, color, Cc::Add, &flag_lead(self.o, b'>', raw), raw)?;
                }
            }
        }
        Ok(())
    }

    fn ed(&mut self, w: &mut Out) -> io::Result<()> {
        for k in (0..self.script.len()).rev() {
            let h = &self.script[k..k + 1];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            num_range(w, f0, l0)?;
            w.write_all(&[b" dac"[ch as usize], b'\n'])?;
            if ch != OLD {
                let mut insert_mode = true;
                for i in f1..=l1 {
                    if !insert_mode {
                        w.write_all(b"a\n")?;
                        insert_mode = true;
                    }
                    let raw = self.b.raw(i as usize);
                    if raw == b".\n" || raw == b"." {
                        w.write_all(b"..\n.\ns/.//\n")?;
                        insert_mode = false;
                    } else {
                        w.write_all(raw)?;
                        if raw.last() != Some(&b'\n') {
                            w.write_all(b"\n")?;
                        }
                    }
                }
                if insert_mode {
                    w.write_all(b".\n")?;
                }
            }
        }
        Ok(())
    }

    fn rcs(&mut self, w: &mut Out) -> io::Result<()> {
        for k in 0..self.script.len() {
            let h = &self.script[k..k + 1];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            let (tf0, tl0) = (f0 + 1, l0 + 1);
            if ch & OLD != 0 {
                writeln!(w, "d{} {}", tf0, if tf0 <= tl0 { tl0 - tf0 + 1 } else { 1 })?;
            }
            if ch & NEW != 0 {
                let (tf1, tl1) = (f1 + 1, l1 + 1);
                writeln!(w, "a{} {}", tl0, if tf1 <= tl1 { tl1 - tf1 + 1 } else { 1 })?;
                for i in f1..=l1 {
                    let raw = self.b.raw(i as usize);
                    w.write_all(raw)?;
                    if raw.last() != Some(&b'\n') {
                        w.write_all(b"\n")?;
                    }
                }
            }
        }
        Ok(())
    }

    // --- side by side -----------------------------------------------------

    fn sdiff_geometry(&self) -> (usize, usize) {
        let t = if self.o.expand_tabs { 1 } else { self.o.tabsize };
        let width = self.o.width;
        let off = (width + t + 3) / (2 * t) * t;
        let hw = (off.saturating_sub(3)).min(width.saturating_sub(off));
        let c2o = if hw > 0 { off } else { width };
        (hw, c2o)
    }

    fn tab_from_to(&self, w: &mut Out, mut from: usize, to: usize) -> io::Result<usize> {
        let ts = self.o.tabsize;
        if !self.o.expand_tabs {
            let mut tab = from + ts - from % ts;
            while tab <= to {
                w.write_all(b"\t")?;
                from = tab;
                tab += ts;
            }
        }
        while from < to {
            w.write_all(b" ")?;
            from += 1;
        }
        Ok(to)
    }

    fn half_line(&self, w: &mut Out, raw: &[u8], indent: usize, out_bound: usize) -> io::Result<usize> {
        let ts = self.o.tabsize;
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        let mut k = 0;
        while k < raw.len() {
            let c = raw[k];
            match c {
                b'\n' => return Ok(out_pos),
                b'\t' => {
                    let spaces = ts - in_pos % ts;
                    if in_pos == out_pos {
                        let mut tabstop = out_pos + spaces;
                        if self.o.expand_tabs {
                            if out_bound < tabstop {
                                tabstop = out_bound;
                            }
                            while out_pos < tabstop {
                                w.write_all(b" ")?;
                                out_pos += 1;
                            }
                        } else if tabstop < out_bound {
                            out_pos = tabstop;
                            w.write_all(b"\t")?;
                        }
                    }
                    in_pos += spaces;
                    k += 1;
                }
                b'\r' => {
                    w.write_all(b"\r")?;
                    self.tab_from_to(w, 0, indent)?;
                    in_pos = 0;
                    out_pos = 0;
                    k += 1;
                }
                b'\x08' => {
                    if in_pos != 0 {
                        in_pos -= 1;
                        if in_pos < out_bound {
                            if out_pos <= in_pos {
                                while out_pos < in_pos {
                                    w.write_all(b" ")?;
                                    out_pos += 1;
                                }
                            } else {
                                out_pos = in_pos;
                                w.write_all(b"\x08")?;
                            }
                        }
                    }
                    k += 1;
                }
                0x20..=0x7e => {
                    in_pos += 1;
                    if in_pos <= out_bound {
                        out_pos = in_pos;
                        w.write_all(&[c])?;
                    }
                    k += 1;
                }
                _ => {
                    // UTF-8 sequence: one column per character.
                    let len = match c {
                        0xc2..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf4 => 4,
                        _ => 1,
                    };
                    let end = (k + len).min(raw.len());
                    if len > 1 && std::str::from_utf8(&raw[k..end]).is_ok() {
                        in_pos += 1;
                        if in_pos <= out_bound {
                            out_pos = in_pos;
                            w.write_all(&raw[k..end])?;
                        }
                        k = end;
                    } else {
                        if in_pos < out_bound {
                            w.write_all(&[c])?;
                        }
                        k += 1;
                    }
                }
            }
        }
        Ok(out_pos)
    }

    fn sdiff_line(&self, w: &mut Out, color: &mut Color, left: Option<&[u8]>, sep: u8, right: Option<&[u8]>) -> io::Result<()> {
        let (hw, c2o) = self.sdiff_geometry();
        let mut col = 0usize;
        let mut put_nl = false;
        let reset = match sep {
            b'<' => {
                color.set(w, Cc::Del)?;
                true
            }
            b'>' => {
                color.set(w, Cc::Add)?;
                true
            }
            _ => false,
        };
        if let Some(l) = left {
            put_nl |= l.last() == Some(&b'\n');
            col = self.half_line(w, l, 0, hw)?;
        }
        if sep != b' ' {
            col = self.tab_from_to(w, col, (hw + c2o - 1) / 2)? + 1;
            let mut s = sep;
            if sep == b'|' {
                let rn = right.map(|r| r.last() == Some(&b'\n')).unwrap_or(false);
                if put_nl != rn {
                    s = if put_nl { b'/' } else { b'\\' };
                }
            }
            w.write_all(&[s])?;
        }
        if let Some(r) = right {
            put_nl |= r.last() == Some(&b'\n');
            if !r.is_empty() && r[0] != b'\n' {
                col = self.tab_from_to(w, col, c2o)?;
                self.half_line(w, r, col, hw)?;
            }
        }
        if put_nl {
            w.write_all(b"\n")?;
        }
        if reset {
            color.set(w, Cc::Reset)?;
        }
        Ok(())
    }

    fn sdiff_common(&self, w: &mut Out, color: &mut Color, next: &mut (usize, usize), lim0: usize, lim1: usize) -> io::Result<()> {
        let (mut i0, mut i1) = *next;
        if !self.o.suppress_common && (i0 != lim0 || i1 != lim1) {
            if self.o.left_column {
                while i0 < lim0 {
                    self.sdiff_line(w, color, Some(self.a.raw(i0)), b'(', None)?;
                    i0 += 1;
                }
            } else {
                while i0 < lim0 && i1 < lim1 {
                    self.sdiff_line(w, color, Some(self.a.raw(i0)), b' ', Some(self.b.raw(i1)))?;
                    i0 += 1;
                    i1 += 1;
                }
                while i1 < lim1 {
                    self.sdiff_line(w, color, None, b')', Some(self.b.raw(i1)))?;
                    i1 += 1;
                }
                while i0 < lim0 {
                    self.sdiff_line(w, color, Some(self.a.raw(i0)), b'(', None)?;
                    i0 += 1;
                }
            }
        }
        *next = (lim0, lim1);
        Ok(())
    }

    fn side_by_side(&mut self, w: &mut Out, color: &mut Color) -> io::Result<()> {
        let mut next = (0usize, 0usize);
        for k in 0..self.script.len() {
            let h = &self.script[k..k + 1];
            let (f0, l0, f1, l1, ch) = analyze(h);
            if ch == 0 {
                continue;
            }
            self.sdiff_common(w, color, &mut next, f0 as usize, f1 as usize)?;
            let (mut first0, mut first1) = (f0, f1);
            let mut ch = ch;
            if ch == OLD | NEW {
                let (mut i, mut j) = (f0, f1);
                while i <= l0 && j <= l1 {
                    self.sdiff_line(w, color, Some(self.a.raw(i as usize)), b'|', Some(self.b.raw(j as usize)))?;
                    i += 1;
                    j += 1;
                }
                ch = if i <= l0 { OLD } else { 0 } | if j <= l1 { NEW } else { 0 };
                first0 = i;
                first1 = j;
                next = (i as usize, j as usize);
            }
            if ch & NEW != 0 {
                let mut j = first1;
                while j <= l1 {
                    self.sdiff_line(w, color, None, b'>', Some(self.b.raw(j as usize)))?;
                    j += 1;
                }
                next.1 = j as usize;
            }
            if ch & OLD != 0 {
                let mut i = first0;
                while i <= l0 {
                    self.sdiff_line(w, color, Some(self.a.raw(i as usize)), b'<', None)?;
                    i += 1;
                }
                next.0 = i as usize;
            }
        }
        self.sdiff_common(w, color, &mut next, self.a.n(), self.b.n())
    }
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

enum Kind {
    Missing,
    Dir(PathBuf),
    File { path: Option<PathBuf>, mtime: (i64, u32), empty: bool },
    Stdin,
    Null,
}

fn classify(cwd: &Path, name: &str) -> io::Result<Kind> {
    if name == "-" {
        return Ok(Kind::Stdin);
    }
    if let Some(d) = qcore::special_dev(name) {
        match d {
            qcore::Dev::Null => return Ok(Kind::Null),
            qcore::Dev::Stdin | qcore::Dev::Fd(0) => return Ok(Kind::Stdin),
            _ => {}
        }
    }
    let p = qcore::resolve(cwd, name);
    match std::fs::metadata(&p) {
        Ok(m) if m.is_dir() => Ok(Kind::Dir(p)),
        Ok(m) => {
            let mt = m.modified().map(crate::meta::systime_unix).unwrap_or((0, 0));
            Ok(Kind::File { path: Some(p), mtime: mt, empty: m.len() == 0 })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Kind::Missing),
        Err(e) => Err(e),
    }
}

fn type_name(k: &Kind) -> &'static str {
    match k {
        Kind::Dir(_) => "directory",
        Kind::File { empty: true, .. } => "regular empty file",
        Kind::File { .. } => "regular file",
        Kind::Null => "character special file",
        Kind::Stdin => "fifo",
        Kind::Missing => "nonexistent file",
    }
}

struct Differ<'c> {
    out: Out<'c>,
    err: &'c mut dyn Write,
    stdin: &'c mut dyn Read,
    stdin_data: Option<Vec<u8>>,
    cwd: &'c Path,
    o: Opts,
    color: Color,
    io_err: Option<io::Error>,
}

impl Differ<'_> {
    fn error(&mut self, name: &str, e: &io::Error) {
        let _ = self.out.flush();
        let _ = writeln!(self.err, "diff: {}: {}", name, qcore::strerror(e));
    }

    fn msg(&mut self, s: &str) {
        if let Err(e) = self.out.write_all(s.as_bytes()) {
            self.io_err.get_or_insert(e);
        }
    }

    fn read(&mut self, k: &Kind) -> io::Result<(Vec<u8>, (i64, u32))> {
        match k {
            Kind::Missing | Kind::Null => Ok((Vec::new(), (0, 0))),
            Kind::Dir(_) => Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory")),
            Kind::Stdin => {
                if self.stdin_data.is_none() {
                    let mut v = Vec::new();
                    self.stdin.read_to_end(&mut v)?;
                    self.stdin_data = Some(v);
                }
                Ok((self.stdin_data.clone().unwrap_or_default(), time::now()))
            }
            Kind::File { path, mtime, .. } => {
                let p = path.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
                Ok((std::fs::read(p)?, *mtime))
            }
        }
    }

    fn compare(&mut self, name0: &str, name1: &str, depth: usize) -> i32 {
        if qcore::interrupted() {
            return 130;
        }
        let k0 = match classify(self.cwd, name0) {
            Ok(k) => k,
            Err(e) => {
                self.error(name0, &e);
                return 2;
            }
        };
        let k1 = match classify(self.cwd, name1) {
            Ok(k) => k,
            Err(e) => {
                self.error(name1, &e);
                return 2;
            }
        };
        let missing0 = matches!(k0, Kind::Missing);
        let missing1 = matches!(k1, Kind::Missing);
        if missing0 && (missing1 || !(self.o.new_file || self.o.unidir_new_file)) {
            self.error(name0, &io::Error::from(io::ErrorKind::NotFound));
            return 2;
        }
        if missing1 && !self.o.new_file {
            self.error(name1, &io::Error::from(io::ErrorKind::NotFound));
            return 2;
        }
        let dir0 = matches!(k0, Kind::Dir(_)) || (missing0 && matches!(k1, Kind::Dir(_)));
        let dir1 = matches!(k1, Kind::Dir(_)) || (missing1 && matches!(k0, Kind::Dir(_)));
        if dir0 && dir1 {
            if depth > 0 && !self.o.recursive {
                self.msg(&format!("Common subdirectories: {name0} and {name1}\n"));
                return 0;
            }
            return self.compare_dirs(name0, &k0, name1, &k1, depth);
        }
        if dir0 != dir1 {
            if depth == 0 {
                let (dname, fname) = if dir0 { (name0, name1) } else { (name1, name0) };
                if fname == "-" || matches!(if dir0 { &k1 } else { &k0 }, Kind::Stdin) {
                    let _ = self.out.flush();
                    let _ = writeln!(self.err, "diff: cannot compare '-' to a directory");
                    return 2;
                }
                let joined = common::join_disp(dname, common::base_name(fname));
                return if dir0 { self.compare(&joined, name1, depth) } else { self.compare(name0, &joined, depth) };
            }
            let m = format!("File {} is a {} while file {} is a {}\n", name0, type_name(&k0), name1, type_name(&k1));
            self.msg(&m);
            return 1;
        }
        self.diff_files(name0, &k0, name1, &k1, depth)
    }

    fn list_dir(&mut self, name: &str, k: &Kind) -> Option<Vec<String>> {
        let Kind::Dir(p) = k else { return Some(Vec::new()) };
        match std::fs::read_dir(p) {
            Ok(rd) => {
                let mut v: Vec<String> = Vec::new();
                for e in rd {
                    match e {
                        Ok(e) => {
                            let n = e.file_name().to_string_lossy().into_owned();
                            let excluded = self.o.excludes.iter().any(|pat| {
                                qcore::fnmatch(pat, &n, qcore::FnmatchFlags { period: false, ..Default::default() })
                            });
                            if !excluded {
                                v.push(n);
                            }
                        }
                        Err(e) => {
                            self.error(name, &e);
                            return None;
                        }
                    }
                }
                v.sort();
                Some(v)
            }
            Err(e) => {
                self.error(name, &e);
                None
            }
        }
    }

    fn compare_dirs(&mut self, name0: &str, k0: &Kind, name1: &str, k1: &Kind, depth: usize) -> i32 {
        let (Some(l0), Some(l1)) = (self.list_dir(name0, k0), self.list_dir(name1, k1)) else { return 2 };
        let start = if depth == 0 { self.o.starting_file.clone() } else { None };
        let mut status = 0;
        let (mut i, mut j) = (0, 0);
        while i < l0.len() || j < l1.len() {
            if qcore::interrupted() {
                return 130;
            }
            let ord = match (l0.get(i), l1.get(j)) {
                (Some(a), Some(b)) => a.cmp(b),
                (Some(_), None) => std::cmp::Ordering::Less,
                _ => std::cmp::Ordering::Greater,
            };
            let entry = match ord {
                std::cmp::Ordering::Greater => &l1[j],
                _ => &l0[i],
            };
            let skip = start.as_ref().is_some_and(|s| entry.as_str() < s.as_str());
            let r = match ord {
                std::cmp::Ordering::Equal => {
                    let r = if skip {
                        0
                    } else {
                        self.compare(&common::join_disp(name0, entry), &common::join_disp(name1, entry), depth + 1)
                    };
                    i += 1;
                    j += 1;
                    r
                }
                std::cmp::Ordering::Less => {
                    i += 1;
                    if skip {
                        0
                    } else if self.o.new_file {
                        self.compare(&common::join_disp(name0, entry), &common::join_disp(name1, entry), depth + 1)
                    } else {
                        self.msg(&format!("Only in {name0}: {entry}\n"));
                        1
                    }
                }
                std::cmp::Ordering::Greater => {
                    j += 1;
                    if skip {
                        0
                    } else if self.o.new_file || self.o.unidir_new_file {
                        self.compare(&common::join_disp(name0, entry), &common::join_disp(name1, entry), depth + 1)
                    } else {
                        self.msg(&format!("Only in {name1}: {entry}\n"));
                        1
                    }
                }
            };
            if r == 130 {
                return 130;
            }
            status = status.max(r);
        }
        status
    }

    fn header_line(&mut self, name0: &str, name1: &str, depth: usize) -> io::Result<()> {
        if depth > 0 {
            self.color.set(&mut self.out, Cc::Header)?;
            write!(self.out, "diff{} {} {}", self.o.switch_string, name0, name1)?;
            self.color.set(&mut self.out, Cc::Reset)?;
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    fn file_label(&mut self, mark: &str, idx: usize, name: &str, mtime: (i64, u32)) -> io::Result<()> {
        self.color.set(&mut self.out, Cc::Header)?;
        if let Some(l) = self.o.labels.get(idx) {
            write!(self.out, "{mark} {l}")?;
        } else {
            let tm = time::to_tm(mtime.0, mtime.1, &self.o.zone);
            let fmt = if self.o.style == Style::Context { "%a %b %e %T %Y" } else { "%Y-%m-%d %H:%M:%S.%N %z" };
            write!(self.out, "{mark} {name}\t{}", time::strftime(fmt, &tm))?;
        }
        self.color.set(&mut self.out, Cc::Reset)?;
        self.out.write_all(b"\n")
    }

    fn diff_files(&mut self, name0: &str, k0: &Kind, name1: &str, k1: &Kind, depth: usize) -> i32 {
        let (d0, t0) = match self.read(k0) {
            Ok(x) => x,
            Err(e) => {
                self.error(name0, &e);
                return 2;
            }
        };
        let (d1, t1) = match self.read(k1) {
            Ok(x) => x,
            Err(e) => {
                self.error(name1, &e);
                return 2;
            }
        };
        let (d0, d1) = if self.o.strip_cr { (strip_cr(d0), strip_cr(d1)) } else { (d0, d1) };
        let identical_msg = |me: &mut Self| {
            if me.o.report_identical {
                me.msg(&format!("Files {name0} and {name1} are identical\n"));
            }
            0
        };
        if d0 == d1 {
            return identical_msg(self);
        }
        let binary = !self.o.text && (is_binary(&d0) || is_binary(&d1));
        if binary {
            if self.o.brief {
                self.msg(&format!("Files {name0} and {name1} differ\n"));
            } else {
                self.msg(&format!("Binary files {name0} and {name1} differ\n"));
            }
            return 1;
        }
        let ignoring = self.o.ignore_case || self.o.ws != Ws::None || self.o.ignore_blank || !self.o.ignore_re.is_empty();
        if self.o.brief && !ignoring {
            self.msg(&format!("Files {name0} and {name1} differ\n"));
            return 1;
        }
        let a = Lines::new(&d0);
        let b = Lines::new(&d1);
        let Some(script) = compute_script(&a, &b, &self.o) else { return 130 };
        if script.iter().all(|c| c.ignore) {
            return identical_msg(self);
        }
        if self.o.brief {
            self.msg(&format!("Files {name0} and {name1} differ\n"));
            return 1;
        }
        let res = (|| -> io::Result<()> {
            self.header_line(name0, name1, depth)?;
            match self.o.style {
                Style::Unified => {
                    self.file_label("---", 0, name0, t0)?;
                    self.file_label("+++", 1, name1, t1)?;
                }
                Style::Context => {
                    self.file_label("***", 0, name0, t0)?;
                    self.file_label("---", 1, name1, t1)?;
                }
                _ => {}
            }
            let o = &self.o;
            let mut pair = Pair {
                a: &a,
                b: &b,
                o,
                script: &script,
                ff: FnFinder { re: o.function_re.as_ref(), last_search: 0, last_match: None },
            };
            let w = &mut self.out;
            let color = &mut self.color;
            match o.style {
                Style::Unified => pair.unified(w, color),
                Style::Context => pair.context(w, color),
                Style::Normal => pair.normal(w, color),
                Style::SideBySide => pair.side_by_side(w, color),
                Style::Ed => pair.ed(w),
                Style::Rcs => pair.rcs(w),
            }
        })();
        if let Err(e) = res {
            self.io_err.get_or_insert(e);
        }
        1
    }
}

fn strip_cr(d: Vec<u8>) -> Vec<u8> {
    if common::find_bytes(&d, b"\r\n").is_none() {
        return d;
    }
    let mut v = Vec::with_capacity(d.len());
    let mut i = 0;
    while i < d.len() {
        if d[i] == b'\r' && i + 1 < d.len() && d[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        v.push(d[i]);
        i += 1;
    }
    v
}

fn is_binary(d: &[u8]) -> bool {
    common::memchr(0, &d[..d.len().min(4096)]).is_some()
}

fn parse_num(prog: &str, err: &mut dyn Write, what: &str, s: &str) -> Option<usize> {
    match s.parse::<usize>() {
        Ok(n) => Some(n),
        Err(_) => {
            common::usage_err(err, prog, format!("invalid {what} '{s}'"));
            None
        }
    }
}

/// `diff [OPTION]... FILES`
pub fn diff(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "diff";
    let mut style: Option<Style> = None;
    let mut context: Option<usize> = None;
    let mut o = Opts {
        style: Style::Normal,
        context: 3,
        brief: false,
        report_identical: false,
        recursive: false,
        new_file: false,
        unidir_new_file: false,
        ignore_case: false,
        ws: Ws::None,
        ignore_blank: false,
        ignore_re: Vec::new(),
        strip_cr: false,
        text: false,
        labels: Vec::new(),
        color: false,
        width: 130,
        suppress_common: false,
        left_column: false,
        expand_tabs: false,
        initial_tab: false,
        suppress_blank_empty: false,
        tabsize: 8,
        minimal: false,
        speed_large: false,
        function_re: None,
        excludes: Vec::new(),
        starting_file: None,
        switch_string: switch_string(args),
        zone: time::zone_from_env(ctx.env),
        horizon: 0,
    };
    let mut horizon_opt = 0usize;
    let mut set_style = |s: Style, err: &mut dyn Write| -> bool {
        if let Some(cur) = style {
            if cur != s {
                common::usage_err(err, prog, "conflicting output style options");
                return false;
            }
        }
        style = Some(s);
        true
    };
    let mut g = Getopt::new(args, DIFF_SHORT, DIFF_LONG);
    while let Some(r) = g.next() {
        let (c, val) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 2;
            }
        };
        let val_s = val.clone().unwrap_or_default();
        match c {
            'a' => o.text = true,
            'b' => o.ws = o.ws.max(Ws::SpaceChange),
            'B' => o.ignore_blank = true,
            'c' => {
                if !set_style(Style::Context, ctx.stderr) {
                    return 2;
                }
            }
            'C' | L_CONTEXT | 'U' | L_UNIFIED => {
                let s = if c == 'C' || c == L_CONTEXT { Style::Context } else { Style::Unified };
                if !set_style(s, ctx.stderr) {
                    return 2;
                }
                if let Some(v) = val {
                    match parse_num(prog, ctx.stderr, "context length", &v) {
                        Some(n) => context = Some(n),
                        None => return 2,
                    }
                }
            }
            'd' => o.minimal = true,
            'D' => {
                common::err(ctx.stderr, prog, "--ifdef is not supported");
                return 2;
            }
            'e' => {
                if !set_style(Style::Ed, ctx.stderr) {
                    return 2;
                }
            }
            'E' => o.ws = o.ws.max(if o.ws == Ws::Trailing { Ws::TabAndTrailing } else { Ws::TabExpansion }),
            'F' | 'I' => match qregex::Regex::new(&val_s, qregex::Syntax::Basic) {
                Ok(re) => {
                    if c == 'F' {
                        o.function_re = Some(re);
                    } else {
                        o.ignore_re.push(re);
                    }
                }
                Err(e) => {
                    common::err(ctx.stderr, prog, format!("{}: {}", val_s, e));
                    return 2;
                }
            },
            'p' => match qregex::Regex::new("^[[:alpha:]$_]", qregex::Syntax::Basic) {
                Ok(re) => o.function_re = Some(re),
                Err(e) => {
                    common::err(ctx.stderr, prog, e);
                    return 2;
                }
            },
            'i' => o.ignore_case = true,
            'l' | L_IGNORE | L_PALETTE => {}
            L_LABEL => o.labels.push(val_s),
            'n' => {
                if !set_style(Style::Rcs, ctx.stderr) {
                    return 2;
                }
            }
            'N' => o.new_file = true,
            'P' => o.unidir_new_file = true,
            'q' => o.brief = true,
            'r' => o.recursive = true,
            's' => o.report_identical = true,
            'S' => o.starting_file = Some(val_s),
            't' => o.expand_tabs = true,
            'T' => o.initial_tab = true,
            'u' => {
                if !set_style(Style::Unified, ctx.stderr) {
                    return 2;
                }
            }
            'w' => o.ws = Ws::AllSpace,
            'W' => match parse_num(prog, ctx.stderr, "width", &val_s) {
                Some(n) if n > 0 => o.width = n,
                _ => return 2,
            },
            'x' => o.excludes.push(val_s),
            'X' => match std::fs::read_to_string(qcore::resolve(ctx.cwd, &val_s)) {
                Ok(s) => o.excludes.extend(s.lines().filter(|l| !l.is_empty()).map(|l| l.to_string())),
                Err(e) => {
                    common::file_err(ctx.stderr, prog, &val_s, &e);
                    return 2;
                }
            },
            'y' => {
                if !set_style(Style::SideBySide, ctx.stderr) {
                    return 2;
                }
            }
            'Z' => o.ws = o.ws.max(if o.ws == Ws::TabExpansion { Ws::TabAndTrailing } else { Ws::Trailing }),
            L_COLOR => {
                o.color = match val.as_deref() {
                    None | Some("always") | Some("yes") | Some("force") => val.is_some() || ctx.stdout_tty,
                    Some("never") | Some("no") | Some("none") => false,
                    Some("auto") | Some("tty") | Some("if-tty") => ctx.stdout_tty,
                    Some(v) => {
                        common::usage_err(ctx.stderr, prog, format!("invalid argument '{v}' for '--color'"));
                        return 2;
                    }
                }
            }
            L_HORIZON => match parse_num(prog, ctx.stderr, "horizon length", &val_s) {
                Some(n) => horizon_opt = n,
                None => return 2,
            },
            L_LEFTCOL => o.left_column = true,
            L_NORMAL => {
                if !set_style(Style::Normal, ctx.stderr) {
                    return 2;
                }
            }
            L_SPEED => o.speed_large = true,
            L_STRIPCR => o.strip_cr = true,
            L_SUPBLANK => o.suppress_blank_empty = true,
            L_SUPCOMMON => o.suppress_common = true,
            L_TABSIZE => match parse_num(prog, ctx.stderr, "tabsize", &val_s) {
                Some(n) if n > 0 => o.tabsize = n,
                _ => return 2,
            },
            'v' | VERSION_OPT => return common::version(ctx.stdout, prog),
            'h' | HELP => return common::help(ctx.stdout, DIFF_USAGE),
            _ => {}
        }
    }
    let ops = g.operands();
    if ops.len() < 2 {
        let m = match ops.first() {
            None => "missing operand".to_string(),
            Some(a) => format!("missing operand after '{a}'"),
        };
        common::usage_err(ctx.stderr, prog, m);
        return 2;
    }
    if ops.len() > 2 {
        common::usage_err(ctx.stderr, prog, format!("extra operand '{}'", ops[2]));
        return 2;
    }
    o.style = style.unwrap_or(Style::Normal);
    o.context = match o.style {
        Style::Unified | Style::Context => context.unwrap_or(3),
        _ => 0,
    };
    o.horizon = horizon_opt.max(o.context);
    let color = Color { on: o.color, last: Cc::Reset };
    let mut d = Differ {
        out: BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout),
        err: &mut *ctx.stderr,
        stdin: &mut *ctx.stdin,
        stdin_data: None,
        cwd: ctx.cwd,
        o,
        color,
        io_err: None,
    };
    let status = d.compare(&ops[0], &ops[1], 0);
    let flushed = d.out.flush();
    let e = d.io_err.take().or(flushed.err());
    if let Some(e) = e {
        let s = common::write_failed(d.err, prog, &e);
        return if s == common::EPIPE_STATUS { s } else { 2 };
    }
    status
}

// ---------------------------------------------------------------------------
// cmp
// ---------------------------------------------------------------------------

const CMP_USAGE: &str = "\
Usage: cmp [OPTION]... FILE1 [FILE2 [SKIP1 [SKIP2]]]
Compare two files byte by byte.

The optional SKIP1 and SKIP2 specify the number of bytes to skip
at the beginning of each file (zero by default).

  -b, --print-bytes          print differing bytes
  -i, --ignore-initial=SKIP         skip first SKIP bytes of both inputs
  -i, --ignore-initial=SKIP1:SKIP2  skip first SKIP1 bytes of FILE1 and
                                      first SKIP2 bytes of FILE2
  -l, --verbose              output byte numbers and differing byte values
  -n, --bytes=LIMIT          compare at most LIMIT bytes
  -s, --quiet, --silent      suppress all normal output
      --help                 display this help and exit
  -v, --version              output version information and exit

Exit status is 0 if inputs are the same, 1 if different, 2 if trouble.
";

fn cmp_skip(s: &str) -> Option<u64> {
    common::parse_size(s)
}

/// Printable rendering of a byte for `cmp -b`.
fn sprintc(c: u8) -> String {
    let mut s = String::new();
    let mut c = c;
    if c >= 128 {
        s.push_str("M-");
        c -= 128;
    }
    if c < 32 {
        s.push('^');
        s.push((c + 64) as char);
    } else if c == 127 {
        s.push_str("^?");
    } else {
        s.push(c as char);
    }
    s
}

fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn skip_bytes(r: &mut dyn Read, mut n: u64) -> io::Result<()> {
    let mut buf = vec![0u8; common::BUF.min(n as usize).max(1)];
    while n > 0 {
        let want = (buf.len() as u64).min(n) as usize;
        let k = r.read(&mut buf[..want])?;
        if k == 0 {
            break;
        }
        n -= k as u64;
    }
    Ok(())
}

/// `cmp [OPTION]... FILE1 [FILE2 [SKIP1 [SKIP2]]]`
pub fn cmp(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "cmp";
    const LONG: &[LongOpt] = &[
        lo("print-bytes", HasArg::No, 'b'),
        lo("ignore-initial", HasArg::Req, 'i'),
        lo("verbose", HasArg::No, 'l'),
        lo("bytes", HasArg::Req, 'n'),
        lo("quiet", HasArg::No, 's'),
        lo("silent", HasArg::No, 's'),
    ];
    let mut print_bytes = false;
    let mut verbose = false;
    let mut silent = false;
    let mut limit: Option<u64> = None;
    let mut skip = [0u64; 2];
    let mut g = Getopt::new(args, "bi:ln:sv", LONG);
    while let Some(r) = g.next() {
        let (c, val) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 2;
            }
        };
        let v = val.unwrap_or_default();
        match c {
            'b' => print_bytes = true,
            'l' => verbose = true,
            's' => silent = true,
            'n' => match common::parse_size(&v) {
                Some(n) => limit = Some(n),
                None => {
                    common::usage_err(ctx.stderr, prog, format!("invalid --bytes value '{v}'"));
                    return 2;
                }
            },
            'i' => {
                let (a, b) = match v.split_once(':') {
                    Some((a, b)) => (a, b),
                    None => (v.as_str(), v.as_str()),
                };
                match (cmp_skip(a), cmp_skip(b)) {
                    (Some(x), Some(y)) => skip = [x, y],
                    _ => {
                        common::usage_err(ctx.stderr, prog, format!("invalid --ignore-initial value '{v}'"));
                        return 2;
                    }
                }
            }
            'v' | VERSION_OPT => return common::version(ctx.stdout, prog),
            HELP => return common::help(ctx.stdout, CMP_USAGE),
            _ => {}
        }
    }
    if verbose && silent {
        common::usage_err(ctx.stderr, prog, "options -l and -s are incompatible");
        return 2;
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, prog, "missing operand after 'cmp'");
        return 2;
    }
    if ops.len() > 4 {
        common::usage_err(ctx.stderr, prog, format!("extra operand '{}'", ops[4]));
        return 2;
    }
    for k in 0..2 {
        if let Some(s) = ops.get(2 + k) {
            match cmp_skip(s) {
                Some(n) => skip[k] = n,
                None => {
                    common::usage_err(ctx.stderr, prog, format!("invalid --ignore-initial value '{s}'"));
                    return 2;
                }
            }
        }
    }
    let n0 = ops[0].clone();
    let n1 = ops.get(1).cloned().unwrap_or_else(|| "-".to_string());
    if n0 == "-" && n1 == "-" {
        return 0;
    }
    // Same file → equal (when skips match).
    if n0 != "-" && n1 != "-" && skip[0] == skip[1] {
        let p0 = qcore::resolve(ctx.cwd, &n0);
        let p1 = qcore::resolve(ctx.cwd, &n1);
        if qcore::special_dev(&n0).is_none() && qcore::special_dev(&n1).is_none() && crate::meta::same_file(&p0, &p1) {
            return 0;
        }
    }
    // Offsets width for -l.
    let size_of = |n: &str| -> Option<u64> {
        if n == "-" || qcore::special_dev(n).is_some() {
            return None;
        }
        std::fs::metadata(qcore::resolve(ctx.cwd, n)).ok().filter(|m| m.is_file()).map(|m| m.len())
    };
    let mut maxoff = limit.unwrap_or(u64::MAX);
    for (k, n) in [&n0, &n1].iter().enumerate() {
        if let Some(sz) = size_of(n) {
            maxoff = maxoff.min(sz.saturating_sub(skip[k]));
        }
    }
    let mut width = 1;
    let mut t = maxoff;
    while t >= 10 {
        t /= 10;
        width += 1;
    }

    let size = ctx.out_buffer(common::BUF);
    let stdin = &mut *ctx.stdin;
    let (mut r0, mut r1): (common::Input, common::Input);
    // Only one of the inputs may be stdin; open the other as a file.
    let mut dummy0: &[u8] = &[];
    let mut dummy1: &[u8] = &[];
    if n0 == "-" || matches!(qcore::special_dev(&n0), Some(qcore::Dev::Stdin)) {
        r0 = match common::open_input(stdin, ctx.cwd, &n0) {
            Ok(r) => r,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n0, &e);
                return 2;
            }
        };
        r1 = match common::open_input(&mut dummy1, ctx.cwd, &n1) {
            Ok(r) => r,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n1, &e);
                return 2;
            }
        };
    } else {
        r0 = match common::open_input(&mut dummy0, ctx.cwd, &n0) {
            Ok(r) => r,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n0, &e);
                return 2;
            }
        };
        r1 = match common::open_input(stdin, ctx.cwd, &n1) {
            Ok(r) => r,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n1, &e);
                return 2;
            }
        };
    }
    for (k, r) in [&mut r0, &mut r1].into_iter().enumerate() {
        if skip[k] > 0 {
            let res = match r {
                common::Input::File(f) => {
                    use std::io::Seek;
                    f.seek(io::SeekFrom::Start(skip[k])).map(|_| ())
                }
                other => skip_bytes(other, skip[k]),
            };
            if let Err(e) = res {
                common::file_err(ctx.stderr, prog, if k == 0 { &n0 } else { &n1 }, &e);
                return 2;
            }
        }
    }
    let mut out = BufWriter::with_capacity(size, &mut *ctx.stdout);
    let mut b0 = vec![0u8; common::BUF];
    let mut b1 = vec![0u8; common::BUF];
    let mut offset: u64 = 0; // bytes compared so far
    let mut lines: u64 = 0; // newlines seen so far
    let mut remaining = limit.unwrap_or(u64::MAX);
    let mut differ = false;
    let mut last_byte_nl = false;
    loop {
        if qcore::interrupted() {
            return 130;
        }
        if remaining == 0 {
            break;
        }
        let want = (b0.len() as u64).min(remaining) as usize;
        let k0 = match read_full(&mut r0, &mut b0[..want]) {
            Ok(n) => n,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n0, &e);
                return 2;
            }
        };
        let k1 = match read_full(&mut r1, &mut b1[..want]) {
            Ok(n) => n,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &n1, &e);
                return 2;
            }
        };
        let m = k0.min(k1);
        let (s0, s1) = (&b0[..m], &b1[..m]);
        if s0 != s1 {
            if verbose {
                for i in 0..m {
                    if s0[i] != s1[i] {
                        differ = true;
                        let pos = offset + i as u64 + 1;
                        let res = if print_bytes {
                            writeln!(
                                out,
                                "{:>w$} {:3o} {:<4} {:3o} {}",
                                pos,
                                s0[i],
                                sprintc(s0[i]),
                                s1[i],
                                sprintc(s1[i]),
                                w = width
                            )
                        } else {
                            writeln!(out, "{:>w$} {:3o} {:3o}", pos, s0[i], s1[i], w = width)
                        };
                        if let Err(e) = res {
                            return common::write_failed(ctx.stderr, prog, &e);
                        }
                    }
                }
            } else {
                let i = (0..m).find(|&i| s0[i] != s1[i]).unwrap_or(0);
                if !silent {
                    let line = lines + common::memcount(b'\n', &s0[..i]) as u64 + 1;
                    let pos = offset + i as u64 + 1;
                    let res = if print_bytes {
                        writeln!(
                            out,
                            "{} {} differ: byte {}, line {} is {:3o} {} {:3o} {}",
                            n0,
                            n1,
                            pos,
                            line,
                            s0[i],
                            sprintc(s0[i]),
                            s1[i],
                            sprintc(s1[i])
                        )
                    } else {
                        writeln!(out, "{n0} {n1} differ: byte {pos}, line {line}")
                    };
                    if let Err(e) = res.and_then(|_| out.flush()) {
                        return common::write_failed(ctx.stderr, prog, &e);
                    }
                }
                return 1;
            }
        }
        if m > 0 {
            lines += common::memcount(b'\n', s0) as u64;
            last_byte_nl = s0[m - 1] == b'\n';
        }
        offset += m as u64;
        remaining -= m as u64;
        if k0 != k1 {
            // EOF on the shorter one.
            let short = if k0 < k1 { &n0 } else { &n1 };
            if let Err(e) = out.flush() {
                return common::write_failed(ctx.stderr, prog, &e);
            }
            if !silent {
                let msg = if offset == 0 {
                    format!("cmp: EOF on {short} which is empty")
                } else if verbose {
                    format!("cmp: EOF on {short} after byte {offset}")
                } else if last_byte_nl {
                    format!("cmp: EOF on {short} after byte {offset}, line {lines}")
                } else {
                    format!("cmp: EOF on {short} after byte {offset}, in line {}", lines + 1)
                };
                let _ = writeln!(ctx.stderr, "{msg}");
            }
            return 1;
        }
        if k0 < want {
            break;
        }
    }
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    if differ { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run_in};

    fn d(t: &TempDir, args: &[&str]) -> (i32, String, String) {
        let mut v = vec!["diff"];
        v.extend_from_slice(args);
        let r = run_in(diff, &v, b"", t.path());
        let o = r.out();
        (r.code, o, r.err)
    }

    fn setmtime(p: &Path, secs: u64, nsec: u32) {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::new(secs, nsec)).unwrap();
    }

    const M1: &[u8] = b"a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\n";
    const M2: &[u8] = b"a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nK\nl\nm\nn\n";

    #[test]
    fn unified_basic() {
        let t = TempDir::new("diffu");
        t.write("m1", M1);
        t.write("m2", M2);
        let (c, o, _) = d(&t, &["-u", "--label", "A", "--label", "B", "m1", "m2"]);
        assert_eq!(c, 1);
        assert_eq!(
            o,
            "--- A\n+++ B\n@@ -1,5 +1,5 @@\n a\n-b\n+B\n c\n d\n e\n@@ -8,6 +8,7 @@\n h\n i\n j\n-k\n+K\n l\n m\n+n\n"
        );
        let (_, o, _) = d(&t, &["-U1", "--label", "A", "--label", "B", "m1", "m2"]);
        assert_eq!(o, "--- A\n+++ B\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -10,4 +10,5 @@\n j\n-k\n+K\n l\n m\n+n\n");
        let (_, o, _) = d(&t, &["-U0", "--label", "A", "--label", "B", "m1", "m2"]);
        assert_eq!(o, "--- A\n+++ B\n@@ -2 +2 @@\n-b\n+B\n@@ -11 +11 @@\n-k\n+K\n@@ -13,0 +14 @@\n+n\n");
        // Merged hunks with larger context.
        let (_, o, _) = d(&t, &["-U4", "--label", "A", "--label", "B", "m1", "m2"]);
        assert!(o.starts_with("--- A\n+++ B\n@@ -1,13 +1,14 @@\n a\n-b\n+B\n"), "{o}");
    }

    #[test]
    fn unified_headers_and_eof() {
        let t = TempDir::new("diffh");
        t.write("x", b"a\nb\nc\n");
        t.write("y", b"a\nB\nc");
        setmtime(&t.join("x"), 1_700_000_000, 123_456_789);
        setmtime(&t.join("y"), 1_700_000_001, 0);
        let (c, o, _) = d(&t, &["-u", "x", "y"]);
        assert_eq!(c, 1);
        assert_eq!(
            o,
            "--- x\t2023-11-14 22:13:20.123456700 +0000\n+++ y\t2023-11-14 22:13:21.000000000 +0000\n@@ -1,3 +1,3 @@\n a\n-b\n-c\n+B\n+c\n\\ No newline at end of file\n"
        );
        let (_, o, _) = d(&t, &["-c", "x", "y"]);
        assert_eq!(
            o,
            "*** x\tTue Nov 14 22:13:20 2023\n--- y\tTue Nov 14 22:13:21 2023\n***************\n*** 1,3 ****\n  a\n! b\n! c\n--- 1,3 ----\n  a\n! B\n! c\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn empty_files() {
        let t = TempDir::new("diffe");
        t.write("e", b"");
        t.write("m1", M1);
        let (_, o, _) = d(&t, &["-u", "--label", "A", "--label", "B", "e", "m1"]);
        assert!(o.starts_with("--- A\n+++ B\n@@ -0,0 +1,13 @@\n+a\n"));
        let (_, o, _) = d(&t, &["-u", "--label", "A", "--label", "B", "m1", "e"]);
        assert!(o.starts_with("--- A\n+++ B\n@@ -1,13 +0,0 @@\n-a\n"));
        let (c, o, _) = d(&t, &["e", "e"]);
        assert_eq!((c, o.as_str()), (0, ""));
    }

    #[test]
    fn normal_ed_rcs_context() {
        let t = TempDir::new("diffn");
        t.write("m1", M1);
        t.write("m2", M2);
        let (_, o, _) = d(&t, &["m1", "m2"]);
        assert_eq!(o, "2c2\n< b\n---\n> B\n11c11\n< k\n---\n> K\n13a14\n> n\n");
        let (_, o, _) = d(&t, &["-e", "m1", "m2"]);
        assert_eq!(o, "13a\nn\n.\n11c\nK\n.\n2c\nB\n.\n");
        let (_, o, _) = d(&t, &["-n", "m1", "m2"]);
        assert_eq!(o, "d2 1\na2 1\nB\nd11 1\na11 1\nK\na13 1\nn\n");
        let (_, o, _) = d(&t, &["-c", "--label", "A", "--label", "B", "m1", "m2"]);
        assert_eq!(
            o,
            "*** A\n--- B\n***************\n*** 1,5 ****\n  a\n! b\n  c\n  d\n  e\n--- 1,5 ----\n  a\n! B\n  c\n  d\n  e\n***************\n*** 8,13 ****\n  h\n  i\n  j\n! k\n  l\n  m\n--- 8,14 ----\n  h\n  i\n  j\n! K\n  l\n  m\n+ n\n"
        );
        t.write("n1", b"a\nb");
        t.write("n2", b"a\nc");
        let (_, o, _) = d(&t, &["n1", "n2"]);
        assert_eq!(o, "2c2\n< b\n\\ No newline at end of file\n---\n> c\n\\ No newline at end of file\n");
        t.write("p1", b"a\nb\n");
        t.write("p2", b"a\nb\nx\ny\n");
        let (_, o, _) = d(&t, &["p1", "p2"]);
        assert_eq!(o, "2a3,4\n> x\n> y\n");
        let (_, o, _) = d(&t, &["p2", "p1"]);
        assert_eq!(o, "3,4d2\n< x\n< y\n");
    }

    #[test]
    fn ambiguous_like_gnu() {
        let t = TempDir::new("diffa");
        // Insertion of a duplicated line: GNU shifts it to the end.
        t.write("a", b"x\ny\ny\nz\n");
        t.write("b", b"x\ny\ny\ny\nz\n");
        let (_, o, _) = d(&t, &["a", "b"]);
        assert_eq!(o, "3a4\n> y\n");
        t.write("c", b"{\n  a;\n}\n{\n  b;\n}\n");
        t.write("e", b"{\n  a;\n}\n{\n  c;\n}\n{\n  b;\n}\n");
        let (_, o, _) = d(&t, &["c", "e"]);
        assert_eq!(o, "4a5,7\n>   c;\n> }\n> {\n");
    }

    #[test]
    fn show_function() {
        let t = TempDir::new("difff");
        t.write("f1", b"#include\nint main() {\n  a;\n  b;\n  c;\n  d;\n  e;\n}\n");
        t.write("f2", b"#include\nint main() {\n  a;\n  b;\n  c;\n  D;\n  e;\n}\n");
        let (_, o, _) = d(&t, &["-p", "-U1", "--label", "x", "--label", "y", "f1", "f2"]);
        assert_eq!(o, "--- x\n+++ y\n@@ -5,3 +5,3 @@ int main() {\n   c;\n-  d;\n+  D;\n   e;\n");
    }

    #[test]
    fn ignore_options() {
        let t = TempDir::new("diffi");
        t.write("a", b"Hello  World\nx\n\n");
        t.write("b", b"hello world \nx\n");
        assert_eq!(d(&t, &["a", "b"]).0, 1);
        assert_eq!(d(&t, &["-i", "-b", "a", "b"]).0, 1); // blank line removed
        let (c, o, _) = d(&t, &["-i", "-b", "-B", "a", "b"]);
        assert_eq!((c, o.as_str()), (0, ""));
        assert_eq!(d(&t, &["-w", "-i", "-B", "a", "b"]).0, 0);
        t.write("c", b"a\r\nb\r\n");
        t.write("e", b"a\nb\n");
        assert_eq!(d(&t, &["--strip-trailing-cr", "c", "e"]).0, 0);
        assert_eq!(d(&t, &["c", "e"]).0, 1);
        t.write("p", b"a\n\nb\n");
        t.write("q", b"a\nb\n");
        assert_eq!(d(&t, &["-B", "p", "q"]), (0, String::new(), String::new()));
        t.write("r1", b"x\n#c1\ny\n");
        t.write("r2", b"x\n#c2\ny\n");
        assert_eq!(d(&t, &["-I", "^#", "r1", "r2"]).0, 0);
    }

    #[test]
    fn brief_identical_binary_missing() {
        let t = TempDir::new("diffb");
        t.write("a", b"1\n");
        t.write("b", b"2\n");
        t.write("c", b"1\n");
        assert_eq!(d(&t, &["-q", "a", "b"]), (1, "Files a and b differ\n".into(), String::new()));
        assert_eq!(d(&t, &["-s", "a", "c"]), (0, "Files a and c are identical\n".into(), String::new()));
        t.write("bin1", b"\x00\x01\x02");
        t.write("bin2", b"\x00\x01\x03");
        assert_eq!(d(&t, &["bin1", "bin2"]), (1, "Binary files bin1 and bin2 differ\n".into(), String::new()));
        assert_eq!(d(&t, &["-a", "bin1", "bin2"]).0, 1);
        let (c, _, e) = d(&t, &["a", "nope"]);
        assert_eq!(c, 2);
        assert_eq!(e, "diff: nope: No such file or directory\n");
        let (c, o, _) = d(&t, &["-N", "-u", "--label", "A", "--label", "B", "a", "nope"]);
        assert_eq!((c, o.as_str()), (1, "--- A\n+++ B\n@@ -1 +0,0 @@\n-1\n"));
        assert_eq!(d(&t, &["a"]).0, 2);
        assert_eq!(d(&t, &["--bogus", "a", "b"]).0, 2);
        assert_eq!(d(&t, &["-u", "-c", "a", "b"]).0, 2);
    }

    #[test]
    fn recursive() {
        let t = TempDir::new("diffr");
        t.write("d1/f", b"1\n");
        t.write("d2/f", b"2\n");
        t.write("d1/only", b"x\n");
        t.write("d1/sub/s", b"same\n");
        t.write("d2/sub/s", b"same\n");
        t.write("d2/new", b"n\n");
        setmtime(&t.join("d1/f"), 0, 0);
        setmtime(&t.join("d2/f"), 86400, 5);
        let (c, o, _) = d(&t, &["-ru", "d1", "d2"]);
        assert_eq!(c, 1);
        assert_eq!(
            o,
            "diff -ru d1/f d2/f\n--- d1/f\t1970-01-01 00:00:00.000000000 +0000\n+++ d2/f\t1970-01-02 00:00:00.000000000 +0000\n@@ -1 +1 @@\n-1\n+2\nOnly in d2: new\nOnly in d1: only\n"
        );
        let (_, o, _) = d(&t, &["d1", "d2"]);
        assert_eq!(
            o,
            "diff d1/f d2/f\n1c1\n< 1\n---\n> 2\nOnly in d2: new\nOnly in d1: only\nCommon subdirectories: d1/sub and d2/sub\n"
        );
        let (_, o, _) = d(&t, &["-rq", "d1", "d2"]);
        assert_eq!(o, "Files d1/f and d2/f differ\nOnly in d2: new\nOnly in d1: only\n");
        let (_, o, _) = d(&t, &["-rN", "-q", "d1", "d2"]);
        assert_eq!(o, "Files d1/f and d2/f differ\nFiles d1/new and d2/new differ\nFiles d1/only and d2/only differ\n");
        // file vs dir
        let (c, o, _) = d(&t, &["d1/f", "d2"]);
        assert_eq!((c, o.as_str()), (1, "1c1\n< 1\n---\n> 2\n"));
        let (_, o, _) = d(&t, &["-x", "only", "-x", "new", "-r", "d1", "d2"]);
        assert_eq!(o, "diff -x only -x new -r d1/f d2/f\n1c1\n< 1\n---\n> 2\n");
    }

    #[test]
    fn color_and_side_by_side() {
        let t = TempDir::new("diffc");
        t.write("x", b"a\nb\nc\n");
        t.write("y", b"a\nB\nc\n");
        let (_, o, _) = d(&t, &["--color=always", "-u", "--label", "x", "--label", "y", "x", "y"]);
        assert_eq!(
            o,
            "\x1b[1m--- x\x1b[0m\n\x1b[1m+++ y\x1b[0m\n\x1b[36m@@ -1,3 +1,3 @@\x1b[0m\n a\n\x1b[31m-b\x1b[0m\n\x1b[32m+B\x1b[0m\n c\n"
        );
        let (_, o, _) = d(&t, &["--color=always", "x", "y"]);
        assert_eq!(o, "\x1b[36m2c2\x1b[0m\n\x1b[31m< b\x1b[0m\n---\n\x1b[32m> B\x1b[0m\n");
        let (_, o, _) = d(&t, &["-y", "x", "y"]);
        assert_eq!(o, "a\t\t\t\t\t\t\t\ta\nb\t\t\t\t\t\t\t      |\tB\nc\t\t\t\t\t\t\t\tc\n");
        t.write("n1", b"a\nb");
        t.write("n2", b"a\nc");
        let (_, o, _) = d(&t, &["-y", "-W", "40", "n1", "n2"]);
        assert_eq!(o, "a\t\t\ta\nb\t\t   |\tc");
        let (_, o, _) = d(&t, &["-y", "--suppress-common-lines", "-W", "40", "x", "y"]);
        assert_eq!(o, "b\t\t   |\tB\n");
    }

    #[test]
    fn stdin_operand() {
        let t = TempDir::new("diffs");
        t.write("a", b"1\n2\n");
        let r = run_in(diff, &["diff", "a", "-"], b"1\n3\n", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "2c2\n< 2\n---\n> 3\n");
        let r = run_in(diff, &["diff", "-", "-"], b"1\n3\n", t.path());
        assert_eq!(r.code, 0);
    }

    #[test]
    fn bigger_random() {
        // Sanity: applying the normal diff must reproduce file b.
        let t = TempDir::new("diffbig");
        let mut s = 12345u64;
        let mut a = Vec::new();
        let mut b = Vec::new();
        for _ in 0..3000 {
            let v = common::splitmix(&mut s) % 20;
            a.push(format!("{}\n", v));
            let r = common::splitmix(&mut s) % 10;
            if r == 0 {
                continue;
            }
            b.push(format!("{}\n", if r == 1 { v + 100 } else { v }));
            if r == 2 {
                b.push("new\n".into());
            }
        }
        t.write("a", a.concat().as_bytes());
        t.write("b", b.concat().as_bytes());
        let (c, o, _) = d(&t, &["-U0", "a", "b"]);
        assert_eq!(c, 1);
        // Apply the unified diff.
        let mut res: Vec<String> = Vec::new();
        let mut ai = 0usize;
        let mut lines = o.lines().skip(2).peekable();
        while let Some(l) = lines.next() {
            if let Some(rest) = l.strip_prefix("@@ -") {
                let r0 = rest.split(' ').next().unwrap();
                let mut it = r0.split(',');
                let st: usize = it.next().unwrap().parse().unwrap();
                let cnt: usize = it.next().map(|x| x.parse().unwrap()).unwrap_or(1);
                let start = if cnt == 0 { st } else { st - 1 };
                while ai < start {
                    res.push(a[ai].clone());
                    ai += 1;
                }
                while let Some(n) = lines.peek() {
                    if n.starts_with("@@") {
                        break;
                    }
                    let n = lines.next().unwrap();
                    if n.starts_with('-') {
                        ai += 1;
                    } else if let Some(p) = n.strip_prefix('+') {
                        res.push(format!("{p}\n"));
                    }
                }
            }
        }
        while ai < a.len() {
            res.push(a[ai].clone());
            ai += 1;
        }
        assert_eq!(res.concat(), b.concat());
    }

    fn c(t: &TempDir, args: &[&str]) -> (i32, String, String) {
        let mut v = vec!["cmp"];
        v.extend_from_slice(args);
        let r = run_in(cmp, &v, b"", t.path());
        let o = r.out();
        (r.code, o, r.err)
    }

    #[test]
    fn cmp_messages() {
        let t = TempDir::new("cmp");
        t.write("c1", b"abc\ndef\n");
        t.write("c2", b"abc\ndxf\n");
        t.write("c3", b"abc");
        t.write("c4", b"");
        t.write("e1", b"abc\n");
        assert_eq!(c(&t, &["c1", "c2"]), (1, "c1 c2 differ: byte 6, line 2\n".into(), String::new()));
        assert_eq!(c(&t, &["-b", "c1", "c2"]).1, "c1 c2 differ: byte 6, line 2 is 145 e 170 x\n");
        assert_eq!(c(&t, &["-l", "c1", "c2"]).1, "6 145 170\n");
        assert_eq!(c(&t, &["-lb", "c1", "c2"]).1, "6 145 e    170 x\n");
        assert_eq!(c(&t, &["c1", "c3"]), (1, String::new(), "cmp: EOF on c3 after byte 3, in line 1\n".into()));
        assert_eq!(c(&t, &["c1", "e1"]).2, "cmp: EOF on e1 after byte 4, line 1\n");
        assert_eq!(c(&t, &["c4", "c1"]).2, "cmp: EOF on c4 which is empty\n");
        assert_eq!(c(&t, &["-l", "c1", "c3"]).2, "cmp: EOF on c3 after byte 3\n");
        assert_eq!(c(&t, &["-n", "3", "c1", "c2"]).0, 0);
        assert_eq!(c(&t, &["-i", "5", "c1", "c2"]).1, "c1 c2 differ: byte 1, line 1\n");
        assert_eq!(c(&t, &["c1", "c2", "5", "5"]).1, "c1 c2 differ: byte 1, line 1\n");
        assert_eq!(c(&t, &["-i", "4:4", "c1", "c2"]).1, "c1 c2 differ: byte 2, line 1\n");
        assert_eq!(c(&t, &["-s", "c1", "c2"]), (1, String::new(), String::new()));
        assert_eq!(c(&t, &["c1", "c1"]).0, 0);
        assert_eq!(c(&t, &["nonexist", "c1"]), (2, String::new(), "cmp: nonexist: No such file or directory\n".into()));
        t.write("b1", b"x\x01y\x80z");
        t.write("b2", b"x\x02y\x81z");
        assert_eq!(c(&t, &["-l", "b1", "b2"]).1, "2   1   2\n4 200 201\n");
        assert_eq!(c(&t, &["-lb", "b1", "b2"]).1, "2   1 ^A     2 ^B\n4 200 M-^@ 201 M-^A\n");
        let r = run_in(cmp, &["cmp", "-", "c1"], b"abc\ndxf\n", t.path());
        assert_eq!(r.out(), "- c1 differ: byte 6, line 2\n");
        // Large identical + one difference far in.
        let mut big = vec![b'a'; 300_000];
        t.write("g1", &big);
        big[250_000] = b'b';
        t.write("g2", &big);
        assert_eq!(c(&t, &["g1", "g2"]).1, "g1 g2 differ: byte 250001, line 1\n");
    }
}
