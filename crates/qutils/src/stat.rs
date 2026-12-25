//! `stat`, `du`, `df`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use crate::common::{self, Ctx, Getopt, HasArg, LongOpt, HELP, VERSION_OPT, lo};
use crate::meta::{self, ExecCheck};
use crate::time::{self, Zone};
use crate::win;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("stat", stat), ("du", du), ("df", df)];

const UID: u32 = 1000;
const GID: u32 = 1000;

// ===========================================================================
// stat
// ===========================================================================

const STAT_USAGE: &str = "Usage: stat [OPTION]... FILE...
Display file or file system status.

  -L, --dereference     follow links
  -f, --file-system     display file system status instead of file status
  -c  --format=FORMAT   use the specified FORMAT instead of the default;
                          output a newline after each use of FORMAT
      --printf=FORMAT   like --format, but interpret backslash escapes,
                          and do not output a mandatory trailing newline
  -t, --terse           print the information in terse form
      --help            display this help and exit
      --version         output version information and exit

Valid format sequences for files: %a %A %b %B %d %D %f %F %g %G %h %i %m
%n %N %o %s %t %T %u %U %w %W %x %X %y %Y %z %Z %%
File system sequences (-f): %a %b %c %d %f %i %l %n %s %S %t %T %%
";

const L_PRINTF: char = '\u{E200}';
const L_CACHED: char = '\u{E201}';

const STAT_LONG: &[LongOpt] = &[
    lo("dereference", HasArg::No, 'L'),
    lo("file-system", HasArg::No, 'f'),
    lo("format", HasArg::Req, 'c'),
    lo("printf", HasArg::Req, L_PRINTF),
    lo("terse", HasArg::No, 't'),
    lo("cached", HasArg::Req, L_CACHED),
];

const FMT_TERSE_FS: &str = "%n %i %l %t %s %S %b %f %a %c %d\n";
const FMT_TERSE: &str = "%n %s %b %f %u %g %D %i %h %t %T %X %Y %Z %W %o\n";
const FMT_FS: &str = "  File: \"%n\"\n    ID: %-8i Namelen: %-7l Type: %T\nBlock size: %-10s Fundamental block size: %S\nBlocks: Total: %-10b Free: %-10f Available: %a\nInodes: Total: %-10c Free: %d\n";

fn default_file_format(device: bool) -> String {
    let mut f = String::from("  File: %N\n  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\n");
    if device {
        f.push_str("Device: %Hd,%Ld\tInode: %-11i Links: %-5h Device type: %Hr,%Lr\n");
    } else {
        f.push_str("Device: %Hd,%Ld\tInode: %-11i Links: %h\n");
    }
    f.push_str("Access: (%04a/%10.10A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\n");
    f.push_str("Access: %x\nModify: %y\nChange: %z\n Birth: %w\n");
    f
}

/// Everything `stat` can print about a file.
struct FileInfo {
    name: String,
    mode: u32,
    size: u64,
    blocks: u64,
    nlink: u64,
    ino: u64,
    dev: u64,
    atime: (i64, u32),
    mtime: (i64, u32),
    ctime: (i64, u32),
    btime: Option<(i64, u32)>,
    link: Option<String>,
    mount: String,
}

fn mount_point(path: &Path) -> String {
    let d = qcore::display_path(path);
    let (root, _) = qcore::split_root(&d);
    let b = root.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        format!("/{}", (b[0] as char).to_ascii_lowercase())
    } else if root.is_empty() {
        "/".into()
    } else {
        root.trim_end_matches('/').to_string()
    }
}

fn gather(cwd: &Path, name: &str, follow: bool) -> io::Result<FileInfo> {
    if name == "-" || qcore::special_dev(name).is_some() {
        let (now, _) = time::now();
        return Ok(FileInfo {
            name: name.to_string(),
            mode: meta::dev_mode(),
            size: 0,
            blocks: 0,
            nlink: 1,
            ino: 0,
            dev: 0,
            atime: (now, 0),
            mtime: (now, 0),
            ctime: (now, 0),
            btime: None,
            link: None,
            mount: "/dev".into(),
        });
    }
    let path = qcore::resolve(cwd, name);
    let md = if follow { std::fs::metadata(&path)? } else { std::fs::symlink_metadata(&path)? };
    let mode = meta::mode_of(&path, &md, ExecCheck::Full);
    let (dev, ino, nlink) = match win::file_info(&path, follow) {
        Ok(i) => (
            i.dwVolumeSerialNumber as u64,
            ((i.nFileIndexHigh as u64) << 32) | i.nFileIndexLow as u64,
            i.nNumberOfLinks as u64,
        ),
        Err(_) => (0, 0, 1),
    };
    let mtime = meta::mtime(&md);
    let ctime = match win::file_basic_info(&path, follow) {
        Ok(b) if b.ChangeTime > 0 => meta::ticks_to_unix(b.ChangeTime as u64),
        _ => mtime,
    };
    let size = if md.is_dir() { 0 } else { md.len() };
    let link = if md.file_type().is_symlink() { meta::link_target(&path) } else { None };
    Ok(FileInfo {
        name: name.to_string(),
        mode,
        size,
        blocks: meta::alloc_size(size) / 512,
        nlink,
        ino,
        dev,
        atime: meta::atime(&md),
        mtime,
        ctime,
        btime: Some(meta::btime(&md)),
        link,
        mount: mount_point(&path),
    })
}

fn file_type_name(mode: u32, size: u64) -> &'static str {
    match mode & meta::S_IFMT {
        meta::S_IFDIR => "directory",
        meta::S_IFLNK => "symbolic link",
        meta::S_IFCHR => "character special file",
        meta::S_IFBLK => "block special file",
        meta::S_IFIFO => "fifo",
        meta::S_IFSOCK => "socket",
        _ => {
            if size == 0 {
                "regular empty file"
            } else {
                "regular file"
            }
        }
    }
}

fn dev_major(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)
}

fn dev_minor(dev: u64) -> u64 {
    (dev & 0xff) | ((dev >> 12) & !0xff)
}

/// A parsed `%[flags][width][.prec]` directive.
struct Spec<'a> {
    flags: &'a str,
    width: Option<usize>,
    prec: Option<usize>,
}

impl Spec<'_> {
    fn pad(&self, s: &str, numeric: bool) -> String {
        let s = match (self.prec, numeric) {
            (Some(p), false) => s.chars().take(p).collect::<String>(),
            _ => s.to_string(),
        };
        let w = self.width.unwrap_or(0);
        let len = s.chars().count();
        if len >= w {
            return s;
        }
        let fill = w - len;
        if self.flags.contains('-') {
            format!("{s}{}", " ".repeat(fill))
        } else if numeric && self.flags.contains('0') {
            let (sign, digits) = match s.strip_prefix('-') {
                Some(d) => ("-", d),
                None => match s.strip_prefix('+') {
                    Some(d) => ("+", d),
                    None => ("", s.as_str()),
                },
            };
            format!("{sign}{}{digits}", "0".repeat(fill))
        } else {
            format!("{}{s}", " ".repeat(fill))
        }
    }

    fn num(&self, n: i128) -> String {
        let mut s = n.to_string();
        if let Some(p) = self.prec {
            let neg = s.starts_with('-');
            let digits = s.trim_start_matches('-').to_string();
            if digits.len() < p {
                s = format!("{}{}{}", if neg { "-" } else { "" }, "0".repeat(p - digits.len()), digits);
            }
        }
        if n >= 0 {
            if self.flags.contains('+') {
                s.insert(0, '+');
            } else if self.flags.contains(' ') {
                s.insert(0, ' ');
            }
        }
        self.pad(&s, true)
    }

    fn octal(&self, n: u64) -> String {
        let mut s = format!("{n:o}");
        if self.flags.contains('#') && !s.starts_with('0') {
            s.insert(0, '0');
        }
        if let Some(p) = self.prec {
            if s.len() < p {
                s = format!("{}{}", "0".repeat(p - s.len()), s);
            }
        }
        self.pad(&s, true)
    }

    fn hex(&self, n: u64) -> String {
        let mut s = format!("{n:x}");
        if self.flags.contains('#') && n != 0 {
            s.insert_str(0, "0x");
        }
        self.pad(&s, true)
    }

    /// Epoch seconds with optional fractional precision.
    fn epoch(&self, t: (i64, u32)) -> String {
        let mut s = t.0.to_string();
        if let Some(p) = self.prec {
            if p > 0 {
                let ns = format!("{:09}", t.1);
                s.push('.');
                if p <= 9 {
                    s.push_str(&ns[..p]);
                } else {
                    s.push_str(&ns);
                    s.push_str(&"0".repeat(p - 9));
                }
            }
        }
        Spec { flags: self.flags, width: self.width, prec: None }.pad(&s, true)
    }
}

/// Iterate a stat format string, calling `conv(spec, modifier, conv_char)`
/// for each directive. `modifier` is `H`/`L` for `%Hd` style.
fn format_with(fmt: &str, mut conv: impl FnMut(&Spec, Option<char>, char) -> Option<String>) -> String {
    let mut out = String::with_capacity(fmt.len() + 64);
    let b = fmt.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            let st = i;
            while i < b.len() && b[i] != b'%' {
                i += 1;
            }
            out.push_str(&fmt[st..i]);
            continue;
        }
        let start = i;
        i += 1;
        let fs = i;
        while i < b.len() && b"-+ #0'I".contains(&b[i]) {
            i += 1;
        }
        let flags = &fmt[fs..i];
        let mut width = None;
        while i < b.len() && b[i].is_ascii_digit() {
            width = Some(width.unwrap_or(0usize).saturating_mul(10).saturating_add((b[i] - b'0') as usize));
            i += 1;
        }
        let mut prec = None;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let mut p = 0usize;
            while i < b.len() && b[i].is_ascii_digit() {
                p = p.saturating_mul(10).saturating_add((b[i] - b'0') as usize);
                i += 1;
            }
            prec = Some(p);
        }
        let mut modifier = None;
        if i < b.len() && (b[i] == b'H' || b[i] == b'L') && i + 1 < b.len() && matches!(b[i + 1], b'd' | b'r') {
            modifier = Some(b[i] as char);
            i += 1;
        }
        if i >= b.len() {
            out.push_str(&fmt[start..]);
            break;
        }
        let c = fmt[i..].chars().next().unwrap_or('%');
        i += c.len_utf8();
        if c == '%' {
            out.push('%');
            continue;
        }
        let spec = Spec { flags, width: width.map(|w| w.min(4096)), prec: prec.map(|p| p.min(4096)) };
        match conv(&spec, modifier, c) {
            Some(s) => out.push_str(&s),
            None => {
                out.push('?');
            }
        }
    }
    out
}

fn human_time(t: (i64, u32), zone: &Zone) -> String {
    let tm = time::to_tm(t.0, t.1, zone);
    time::strftime("%Y-%m-%d %H:%M:%S.%N %z", &tm)
}

fn quote_name(s: &str) -> String {
    common::quote(s)
}

fn file_conv(fi: &FileInfo, zone: &Zone, sp: &Spec, modifier: Option<char>, c: char) -> Option<String> {
    let user = win::user_name();
    Some(match (modifier, c) {
        (Some('H'), 'd') => sp.num(dev_major(fi.dev) as i128),
        (Some('L'), 'd') => sp.num(dev_minor(fi.dev) as i128),
        (Some(_), 'r') => sp.num(0),
        (_, 'a') => sp.octal((fi.mode & 0o7777) as u64),
        (_, 'A') => sp.pad(&meta::mode_string(fi.mode), false),
        (_, 'b') => sp.num(fi.blocks as i128),
        (_, 'B') => sp.num(512),
        (_, 'C') => sp.pad("?", false),
        (_, 'd') => sp.num(fi.dev as i128),
        (_, 'D') => sp.hex(fi.dev),
        (_, 'f') => sp.hex(fi.mode as u64),
        (_, 'F') => sp.pad(file_type_name(fi.mode, fi.size), false),
        (_, 'g') => sp.num(GID as i128),
        (_, 'G') => sp.pad(user, false),
        (_, 'h') => sp.num(fi.nlink as i128),
        (_, 'i') => sp.num(fi.ino as i128),
        (_, 'm') => sp.pad(&fi.mount, false),
        (_, 'n') => sp.pad(&fi.name, false),
        (_, 'N') => {
            let mut s = quote_name(&fi.name);
            if let Some(t) = &fi.link {
                s.push_str(" -> ");
                s.push_str(&quote_name(t));
            }
            sp.pad(&s, false)
        }
        (_, 'o') => sp.num(4096),
        (_, 's') => sp.num(fi.size as i128),
        (_, 't') => sp.hex(0),
        (_, 'T') => sp.hex(0),
        (_, 'u') => sp.num(UID as i128),
        (_, 'U') => sp.pad(user, false),
        (_, 'w') => sp.pad(&fi.btime.map(|t| human_time(t, zone)).unwrap_or_else(|| "-".into()), false),
        (_, 'W') => sp.epoch(fi.btime.unwrap_or((0, 0))),
        (_, 'x') => sp.pad(&human_time(fi.atime, zone), false),
        (_, 'X') => sp.epoch(fi.atime),
        (_, 'y') => sp.pad(&human_time(fi.mtime, zone), false),
        (_, 'Y') => sp.epoch(fi.mtime),
        (_, 'z') => sp.pad(&human_time(fi.ctime, zone), false),
        (_, 'Z') => sp.epoch(fi.ctime),
        _ => return None,
    })
}

struct FsInfo {
    name: String,
    id: u64,
    fstype: String,
    bsize: u64,
    blocks: u64,
    bfree: u64,
    bavail: u64,
}

fn gather_fs(cwd: &Path, name: &str) -> io::Result<FsInfo> {
    let path = qcore::resolve(cwd, name);
    std::fs::metadata(&path)?;
    let d = qcore::display_path(&path);
    let (root, _) = qcore::split_root(&d);
    let root = if root.ends_with('/') { root.to_string() } else { format!("{root}/") };
    let (total, free, avail) = win::disk_space(Path::new(&root)).ok_or_else(io::Error::last_os_error)?;
    let id = win::file_info(Path::new(&root), true).map(|i| i.dwVolumeSerialNumber as u64).unwrap_or(0);
    let bsize = 4096;
    Ok(FsInfo {
        name: name.to_string(),
        id,
        fstype: win::volume_fs(&root).unwrap_or_else(|| "unknown".into()),
        bsize,
        blocks: total / bsize,
        bfree: free / bsize,
        bavail: avail / bsize,
    })
}

fn fs_magic(t: &str) -> u64 {
    match t.to_ascii_uppercase().as_str() {
        "NTFS" => 0x5346544e,
        "FAT32" | "FAT" | "FAT16" => 0x4d44,
        "EXFAT" => 0x2011bab0,
        "REFS" => 0x52654673,
        _ => 0,
    }
}

fn fs_conv(fi: &FsInfo, sp: &Spec, _m: Option<char>, c: char) -> Option<String> {
    Some(match c {
        'a' => sp.num(fi.bavail as i128),
        'b' => sp.num(fi.blocks as i128),
        'c' => sp.num(0),
        'd' => sp.num(0),
        'f' => sp.num(fi.bfree as i128),
        'i' => sp.hex(fi.id),
        'l' => sp.num(255),
        'n' => sp.pad(&fi.name, false),
        's' | 'S' => sp.num(fi.bsize as i128),
        't' => sp.hex(fs_magic(&fi.fstype)),
        'T' => sp.pad(&fi.fstype.to_ascii_lowercase(), false),
        _ => return None,
    })
}

/// Interpret `--printf` backslash escapes.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let c = b[i];
        i += 1;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'e' => out.push(27),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'\'' => out.push(b'\''),
            b'0'..=b'7' => {
                let mut v = (c - b'0') as u32;
                let mut k = 0;
                while k < 2 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    k += 1;
                }
                out.push(v as u8);
            }
            b'x' => {
                let mut v = 0u32;
                let mut k = 0;
                while k < 2 && i < b.len() && b[i].is_ascii_hexdigit() {
                    v = v * 16 + (b[i] as char).to_digit(16).unwrap_or(0);
                    i += 1;
                    k += 1;
                }
                if k == 0 {
                    out.extend_from_slice(b"\\x");
                } else {
                    out.push(v as u8);
                }
            }
            other => {
                out.push(b'\\');
                out.push(other);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn stat(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "stat";
    let mut follow = false;
    let mut fs = false;
    let mut terse = false;
    let mut format: Option<String> = None;
    let mut g = Getopt::new(args, "Lfc:t", STAT_LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 1;
            }
        };
        match c {
            'L' => follow = true,
            'f' => fs = true,
            't' => terse = true,
            'c' => {
                format = v.map(|mut s| {
                    s.push('\n');
                    s
                });
            }
            L_PRINTF => format = v.map(|s| unescape(&s)),
            L_CACHED => {}
            HELP => return common::help(ctx.stdout, STAT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    let files = g.operands();
    if files.is_empty() {
        common::usage_err(ctx.stderr, prog, "missing operand");
        return 1;
    }
    let zone = time::zone_from_env(ctx.env);
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut status = 0;
    for f in &files {
        let text = if fs {
            match gather_fs(ctx.cwd, f) {
                Ok(fi) => {
                    let fmt = format.as_deref().unwrap_or(if terse { FMT_TERSE_FS } else { FMT_FS });
                    format_with(fmt, |sp, m, c| fs_conv(&fi, sp, m, c))
                }
                Err(e) => {
                    common::err(
                        ctx.stderr,
                        prog,
                        format!("cannot read file system information for {}: {}", common::squote(f), qcore::strerror(&e)),
                    );
                    status = 1;
                    continue;
                }
            }
        } else {
            match gather(ctx.cwd, f, follow) {
                Ok(fi) => {
                    let device = matches!(fi.mode & meta::S_IFMT, meta::S_IFCHR | meta::S_IFBLK);
                    let def;
                    let fmt = match &format {
                        Some(s) => s.as_str(),
                        None if terse => FMT_TERSE,
                        None => {
                            def = default_file_format(device);
                            def.as_str()
                        }
                    };
                    format_with(fmt, |sp, m, c| file_conv(&fi, &zone, sp, m, c))
                }
                Err(e) => {
                    common::err(ctx.stderr, prog, format!("cannot statx {}: {}", common::squote(f), qcore::strerror(&e)));
                    status = 1;
                    continue;
                }
            }
        };
        if let Err(e) = out.write_all(text.as_bytes()) {
            return common::write_failed(ctx.stderr, prog, &e);
        }
    }
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    status
}

// ===========================================================================
// du
// ===========================================================================

const DU_USAGE: &str = "Usage: du [OPTION]... [FILE]...
Summarize device usage of the set of FILEs, recursively for directories.

  -0, --null            end each output line with NUL, not newline
  -a, --all             write counts for all files, not just directories
      --apparent-size   print apparent sizes rather than device usage
  -B, --block-size=SIZE  scale sizes by SIZE before printing them
  -b, --bytes           equivalent to '--apparent-size --block-size=1'
  -c, --total           produce a grand total
  -D, --dereference-args  dereference only symlinks listed on the command line
  -d, --max-depth=N     print the total for a directory only if it is N or
                          fewer levels below the command line argument
  -H                    equivalent to --dereference-args (-D)
  -h, --human-readable  print sizes in human readable format (e.g., 1K 234M 2G)
      --inodes          list inode usage information instead of block usage
  -k                    like --block-size=1K
  -L, --dereference     dereference all symbolic links
  -l, --count-links     count sizes many times if hard linked (always)
  -m                    like --block-size=1M
  -P, --no-dereference  don't follow any symbolic links (default)
  -S, --separate-dirs   for directories do not include size of subdirectories
      --si              like -h, but use powers of 1000 not 1024
  -s, --summarize       display only a total for each argument
  -t, --threshold=SIZE  exclude entries smaller than SIZE if positive,
                          or entries greater than SIZE if negative
      --time            show time of the last modification of any file in the
                          directory, or any of its subdirectories
      --time=WORD       show time as WORD instead of modification time:
                          atime, access, use, ctime or status
      --time-style=STYLE  full-iso, long-iso, iso, or +FORMAT
  -X, --exclude-from=FILE  exclude files that match any pattern in FILE
      --exclude=PATTERN  exclude files that match PATTERN
  -x, --one-file-system  skip directories on different file systems (accepted)
      --help            display this help and exit
      --version         output version information and exit
";

const L_APPARENT: char = '\u{E210}';
const L_SI: char = '\u{E211}';
const L_INODES: char = '\u{E212}';
const L_TIME: char = '\u{E213}';
const L_TSTYLE: char = '\u{E214}';
const L_EXCLUDE: char = '\u{E215}';

const DU_LONG: &[LongOpt] = &[
    lo("null", HasArg::No, '0'),
    lo("all", HasArg::No, 'a'),
    lo("apparent-size", HasArg::No, L_APPARENT),
    lo("block-size", HasArg::Req, 'B'),
    lo("bytes", HasArg::No, 'b'),
    lo("total", HasArg::No, 'c'),
    lo("dereference-args", HasArg::No, 'D'),
    lo("max-depth", HasArg::Req, 'd'),
    lo("human-readable", HasArg::No, 'h'),
    lo("inodes", HasArg::No, L_INODES),
    lo("dereference", HasArg::No, 'L'),
    lo("count-links", HasArg::No, 'l'),
    lo("no-dereference", HasArg::No, 'P'),
    lo("separate-dirs", HasArg::No, 'S'),
    lo("si", HasArg::No, L_SI),
    lo("summarize", HasArg::No, 's'),
    lo("threshold", HasArg::Req, 't'),
    lo("time", HasArg::Opt, L_TIME),
    lo("time-style", HasArg::Req, L_TSTYLE),
    lo("exclude-from", HasArg::Req, 'X'),
    lo("exclude", HasArg::Req, L_EXCLUDE),
    lo("one-file-system", HasArg::No, 'x'),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeKind {
    Mtime,
    Atime,
}

struct DuOpts {
    all: bool,
    apparent: bool,
    inodes: bool,
    follow_all: bool,
    separate: bool,
    max_depth: usize,
    excludes: Vec<String>,
    time: Option<TimeKind>,
}

enum Entry {
    File(String, u64, i64),
    Dir(usize),
}

struct Node {
    path: PathBuf,
    disp: String,
    depth: usize,
    own: u64,
    mtime: i64,
    entries: Vec<Entry>,
    err: Option<String>,
}

struct Queue {
    jobs: Vec<usize>,
    active: usize,
}

struct Shared<'o> {
    opts: &'o DuOpts,
    arena: Mutex<Vec<Node>>,
    queue: Mutex<Queue>,
    cv: Condvar,
    stop: AtomicBool,
    workers: AtomicUsize,
    max_workers: usize,
    visited: Mutex<HashSet<(u64, u64)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn excluded(opts: &DuOpts, disp: &str) -> bool {
    if opts.excludes.is_empty() {
        return false;
    }
    let flags = qcore::FnmatchFlags::default();
    for p in &opts.excludes {
        if qcore::fnmatch(p, disp, flags) {
            return true;
        }
        for (i, c) in disp.char_indices() {
            if c == '/' && qcore::fnmatch(p, &disp[i + 1..], flags) {
                return true;
            }
        }
    }
    false
}

fn entry_size(opts: &DuOpts, md: &std::fs::Metadata) -> u64 {
    if opts.inodes {
        1
    } else if md.is_dir() {
        0
    } else if opts.apparent {
        md.len()
    } else {
        meta::alloc_size(md.len())
    }
}

fn entry_time(opts: &DuOpts, md: &std::fs::Metadata) -> i64 {
    match opts.time {
        Some(TimeKind::Atime) => meta::atime(md).0,
        _ => meta::mtime(md).0,
    }
}

/// Read one directory, registering subdirectories as new jobs.
fn process_dir(sh: &Shared, idx: usize) {
    let (path, disp, depth) = {
        let a = lock(&sh.arena);
        (a[idx].path.clone(), a[idx].disp.clone(), a[idx].depth)
    };
    let opts = sh.opts;
    let rd = match std::fs::read_dir(&path) {
        Ok(r) => r,
        Err(e) => {
            lock(&sh.arena)[idx].err =
                Some(format!("cannot read directory {}: {}", common::squote(&disp), qcore::strerror(&e)));
            return;
        }
    };
    let mut own = 0u64;
    let mut mtime = i64::MIN;
    let mut entries: Vec<Entry> = Vec::new();
    let mut new_nodes: Vec<Node> = Vec::new();
    let mut err: Option<String> = None;
    let mut n = 0usize;
    for e in rd {
        n += 1;
        if n % 256 == 0 && (qcore::interrupted() || sh.stop.load(Ordering::Relaxed)) {
            sh.stop.store(true, Ordering::Relaxed);
            break;
        }
        let e = match e {
            Ok(e) => e,
            Err(x) => {
                err = Some(format!("cannot read directory {}: {}", common::squote(&disp), qcore::strerror(&x)));
                continue;
            }
        };
        let name = e.file_name();
        let name = name.to_string_lossy();
        let child = common::join_disp(&disp, &name);
        if excluded(opts, &child) {
            continue;
        }
        let ft = match e.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let mut md = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let mut is_dir = ft.is_dir() && !ft.is_symlink();
        if ft.is_symlink() && opts.follow_all {
            if let Ok(m) = std::fs::metadata(e.path()) {
                is_dir = m.is_dir();
                md = m;
            }
        }
        if is_dir {
            if opts.follow_all {
                if let Some(id) = meta::file_id(&e.path(), true) {
                    if !lock(&sh.visited).insert(id) {
                        continue;
                    }
                }
            }
            let t = entry_time(opts, &md);
            new_nodes.push(Node {
                path: e.path(),
                disp: child,
                depth: depth + 1,
                own: entry_size(opts, &md),
                mtime: t,
                entries: Vec::new(),
                err: None,
            });
            entries.push(Entry::Dir(usize::MAX));
        } else {
            let sz = entry_size(opts, &md);
            let t = entry_time(opts, &md);
            own += sz;
            mtime = mtime.max(t);
            if opts.all {
                entries.push(Entry::File(child, sz, t));
            }
        }
    }
    let mut jobs = Vec::with_capacity(new_nodes.len());
    {
        let mut a = lock(&sh.arena);
        let base = a.len();
        let count = new_nodes.len();
        a.extend(new_nodes);
        let mut k = base;
        for en in entries.iter_mut() {
            if let Entry::Dir(slot) = en {
                *slot = k;
                jobs.push(k);
                k += 1;
            }
        }
        debug_assert_eq!(k, base + count);
        let node = &mut a[idx];
        node.own += own;
        node.mtime = node.mtime.max(mtime);
        node.entries = entries;
        if err.is_some() {
            node.err = err;
        }
    }
    if !jobs.is_empty() {
        let mut q = lock(&sh.queue);
        // Reverse so that popping from the end visits in directory order.
        q.jobs.extend(jobs.into_iter().rev());
        sh.cv.notify_all();
    }
}

fn worker<'scope, 'env>(s: &'scope std::thread::Scope<'scope, 'env>, sh: &'scope Shared<'env>) {
    loop {
        let job = {
            let mut q = lock(&sh.queue);
            loop {
                if sh.stop.load(Ordering::Relaxed) {
                    q.jobs.clear();
                }
                if let Some(j) = q.jobs.pop() {
                    q.active += 1;
                    break Some(j);
                }
                if q.active == 0 {
                    sh.cv.notify_all();
                    break None;
                }
                q = sh.cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(job) = job else { return };
        process_dir(sh, job);
        let pending = {
            let mut q = lock(&sh.queue);
            q.active -= 1;
            if q.jobs.is_empty() && q.active == 0 {
                sh.cv.notify_all();
            }
            q.jobs.len()
        };
        // Grow the pool while there is a backlog.
        if pending > 1 {
            let cur = sh.workers.load(Ordering::Relaxed);
            if cur < sh.max_workers
                && sh.workers.compare_exchange(cur, cur + 1, Ordering::Relaxed, Ordering::Relaxed).is_ok()
            {
                s.spawn(move || worker(s, sh));
            }
        }
    }
}

/// Walk a directory tree; returns the arena (index 0 = root).
fn walk_tree(opts: &DuOpts, root: Node) -> (Vec<Node>, bool) {
    let max_workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let sh = Shared {
        opts,
        arena: Mutex::new(vec![root]),
        queue: Mutex::new(Queue { jobs: vec![0], active: 0 }),
        cv: Condvar::new(),
        stop: AtomicBool::new(false),
        workers: AtomicUsize::new(1),
        max_workers,
        visited: Mutex::new(HashSet::new()),
    };
    std::thread::scope(|s| worker(s, &sh));
    let stopped = sh.stop.load(Ordering::Relaxed);
    (sh.arena.into_inner().unwrap_or_else(|e| e.into_inner()), stopped)
}

struct Printer<'a> {
    human: bool,
    si: bool,
    inodes: bool,
    block: u64,
    threshold: i64,
    eol: u8,
    time_fmt: Option<String>,
    zone: &'a Zone,
}

impl Printer<'_> {
    fn size_str(&self, n: u64) -> String {
        if self.inodes {
            n.to_string()
        } else if self.human || self.si {
            common::human_size(n, self.si)
        } else {
            n.div_ceil(self.block.max(1)).to_string()
        }
    }

    fn passes(&self, n: u64) -> bool {
        if self.threshold > 0 {
            n as i128 >= self.threshold as i128
        } else if self.threshold < 0 {
            n as i128 <= -(self.threshold as i128)
        } else {
            true
        }
    }

    fn line(&self, out: &mut dyn Write, n: u64, t: i64, path: &str) -> io::Result<()> {
        if !self.passes(n) {
            return Ok(());
        }
        let mut s = self.size_str(n);
        s.push('\t');
        if let Some(f) = &self.time_fmt {
            let tm = time::to_tm(t, 0, self.zone);
            s.push_str(&time::strftime(f, &tm));
            s.push('\t');
        }
        s.push_str(path);
        out.write_all(s.as_bytes())?;
        out.write_all(&[self.eol])
    }
}

pub fn du(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "du";
    let mut opts = DuOpts {
        all: false,
        apparent: false,
        inodes: false,
        follow_all: false,
        separate: false,
        max_depth: usize::MAX,
        excludes: Vec::new(),
        time: None,
    };
    let mut follow_args = false;
    let mut summarize = false;
    let mut total = false;
    let mut human = false;
    let mut si = false;
    let mut block: Option<u64> = None;
    let mut threshold: i64 = 0;
    let mut eol = b'\n';
    let mut time_style = String::from("long-iso");
    let mut g = Getopt::new(args, "0abB:cDd:HhkLlmPSst:X:x", DU_LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 1;
            }
        };
        let v = v.unwrap_or_default();
        match c {
            '0' => eol = 0,
            'a' => opts.all = true,
            L_APPARENT => opts.apparent = true,
            'B' => match common::parse_size(&v) {
                Some(n) if n > 0 => {
                    block = Some(n);
                    human = false;
                    si = false;
                }
                _ => {
                    common::err(ctx.stderr, prog, format!("invalid --block-size argument {}", common::squote(&v)));
                    return 1;
                }
            },
            'b' => {
                opts.apparent = true;
                block = Some(1);
                human = false;
                si = false;
            }
            'c' => total = true,
            'D' | 'H' => follow_args = true,
            'd' => match v.parse::<usize>() {
                Ok(n) => opts.max_depth = n,
                Err(_) => {
                    common::err(ctx.stderr, prog, format!("invalid maximum depth {}", common::squote(&v)));
                    return 1;
                }
            },
            'h' => {
                human = true;
                si = false;
            }
            L_SI => {
                si = true;
                human = false;
            }
            L_INODES => opts.inodes = true,
            'k' => {
                block = Some(1024);
                human = false;
                si = false;
            }
            'm' => {
                block = Some(1024 * 1024);
                human = false;
                si = false;
            }
            'L' => opts.follow_all = true,
            'P' => {
                opts.follow_all = false;
                follow_args = false;
            }
            'l' | 'x' => {}
            'S' => opts.separate = true,
            's' => summarize = true,
            't' => {
                let (neg, body) = match v.strip_prefix('-') {
                    Some(b) => (true, b),
                    None => (false, v.as_str()),
                };
                match common::parse_size(body) {
                    Some(n) if !(neg && n == 0) => threshold = if neg { -(n as i64) } else { n as i64 },
                    _ => {
                        common::err(ctx.stderr, prog, format!("invalid --threshold argument {}", common::squote(&v)));
                        return 1;
                    }
                }
            }
            L_TIME => {
                opts.time = Some(match v.as_str() {
                    "" | "mtime" | "modification" => TimeKind::Mtime,
                    "atime" | "access" | "use" => TimeKind::Atime,
                    "ctime" | "status" => TimeKind::Mtime,
                    _ => {
                        common::usage_err(ctx.stderr, prog, format!("invalid argument {} for '--time'", common::squote(&v)));
                        return 1;
                    }
                })
            }
            L_TSTYLE => time_style = v,
            L_EXCLUDE => opts.excludes.push(v),
            'X' => match common::read_input(&mut *ctx.stdin, ctx.cwd, &v) {
                Ok(d) => {
                    for l in common::split_records(&d, b'\n') {
                        let l = String::from_utf8_lossy(l);
                        let l = l.trim_end_matches('\r');
                        if !l.is_empty() {
                            opts.excludes.push(l.to_string());
                        }
                    }
                }
                Err(e) => {
                    common::file_err(ctx.stderr, prog, &v, &e);
                    return 1;
                }
            },
            HELP => return common::help(ctx.stdout, DU_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    if summarize && opts.all {
        common::usage_err(ctx.stderr, prog, "cannot both summarize and show all entries");
        return 1;
    }
    if summarize {
        if opts.max_depth != usize::MAX && opts.max_depth != 0 {
            common::usage_err(ctx.stderr, prog, format!("warning: summarizing conflicts with --max-depth={}", opts.max_depth));
            return 1;
        }
        opts.max_depth = 0;
    }
    let block = block.unwrap_or_else(|| {
        ["DU_BLOCK_SIZE", "BLOCK_SIZE", "BLOCKSIZE"]
            .iter()
            .find_map(|k| ctx.env.iter().rev().find(|(n, _)| n == k).and_then(|(_, v)| common::parse_size(v)))
            .filter(|&n| n > 0)
            .unwrap_or(1024)
    });
    let time_fmt = opts.time.map(|_| match time_style.as_str() {
        "full-iso" => "%Y-%m-%d %H:%M:%S.%N %z".to_string(),
        "iso" => "%Y-%m-%d".to_string(),
        s if s.starts_with('+') => s[1..].to_string(),
        _ => "%Y-%m-%d %H:%M".to_string(),
    });
    let zone = time::zone_from_env(ctx.env);
    let pr = Printer { human, si, inodes: opts.inodes, block, threshold, eol, time_fmt, zone: &zone };
    let mut files = g.operands();
    if files.is_empty() {
        files.push(".".into());
    }
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut status = 0;
    let mut grand = 0u64;
    let mut grand_t = i64::MIN;
    for f in &files {
        if qcore::interrupted() {
            status = 130;
            break;
        }
        let path = qcore::resolve(ctx.cwd, f);
        let md = if follow_args || opts.follow_all { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
        let md = match md {
            Ok(m) => m,
            Err(e) => {
                common::err(ctx.stderr, prog, format!("cannot access {}: {}", common::squote(f), qcore::strerror(&e)));
                status = 1;
                continue;
            }
        };
        let res: io::Result<()> = (|| {
            if !md.is_dir() {
                let sz = entry_size(&opts, &md);
                let t = entry_time(&opts, &md);
                grand += sz;
                grand_t = grand_t.max(t);
                return pr.line(&mut out, sz, t, f);
            }
            let root = Node {
                path: path.clone(),
                disp: f.clone(),
                depth: 0,
                own: entry_size(&opts, &md),
                mtime: entry_time(&opts, &md),
                entries: Vec::new(),
                err: None,
            };
            let (arena, stopped) = walk_tree(&opts, root);
            if stopped {
                status = 130;
                return Ok(());
            }
            // Children always have larger indices than parents: sum in reverse.
            let mut totals: Vec<u64> = arena.iter().map(|n| n.own).collect();
            let mut times: Vec<i64> = arena.iter().map(|n| n.mtime).collect();
            for i in (0..arena.len()).rev() {
                let mut t = totals[i];
                let mut tm = times[i];
                for e in &arena[i].entries {
                    if let Entry::Dir(c) = e {
                        if *c < arena.len() {
                            t += totals[*c];
                            tm = tm.max(times[*c]);
                        }
                    }
                }
                totals[i] = t;
                times[i] = tm;
            }
            // Post-order output with an explicit stack.
            let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
            while let Some(&(idx, pos)) = stack.last() {
                let node = &arena[idx];
                if pos == 0 {
                    if let Some(e) = &node.err {
                        common::err(ctx.stderr, prog, e);
                        status = 1;
                    }
                }
                if pos < node.entries.len() {
                    let en = &node.entries[pos];
                    if let Some(top) = stack.last_mut() {
                        top.1 += 1;
                    }
                    match en {
                        Entry::Dir(c) => {
                            if *c < arena.len() {
                                stack.push((*c, 0));
                            }
                        }
                        Entry::File(p, sz, t) => {
                            if node.depth < opts.max_depth {
                                pr.line(&mut out, *sz, *t, p)?;
                            }
                        }
                    }
                    continue;
                }
                stack.pop();
                if node.depth <= opts.max_depth {
                    let shown = if opts.separate { node.own } else { totals[idx] };
                    pr.line(&mut out, shown, times[idx], &node.disp)?;
                }
            }
            grand += totals[0];
            grand_t = grand_t.max(times[0]);
            Ok(())
        })();
        if let Err(e) = res {
            return common::write_failed(ctx.stderr, prog, &e);
        }
        if status == 130 {
            break;
        }
    }
    if total && status != 130 {
        let pr2 = Printer { threshold: 0, ..pr };
        if let Err(e) = pr2.line(&mut out, grand, grand_t, "total") {
            return common::write_failed(ctx.stderr, prog, &e);
        }
    }
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    status
}

// ===========================================================================
// df
// ===========================================================================

const DF_USAGE: &str = "Usage: df [OPTION]... [FILE]...
Show information about the file system on which each FILE resides,
or all file systems by default.

  -a, --all             include pseudo, duplicate, inaccessible file systems
  -B, --block-size=SIZE  scale sizes by SIZE before printing them
  -h, --human-readable  print sizes in powers of 1024 (e.g., 1023M)
  -H, --si              print sizes in powers of 1000 (e.g., 1.1G)
  -i, --inodes          list inode information instead of block usage
  -k                    like --block-size=1K
  -l, --local           limit listing to local file systems
      --output[=FIELD_LIST]  use the output format defined by FIELD_LIST
  -P, --portability     use the POSIX output format
      --total           elide all entries insignificant to available space,
                          and produce a grand total
  -t, --type=TYPE       limit listing to file systems of type TYPE
  -T, --print-type      print file system type
  -x, --exclude-type=TYPE   limit listing to file systems not of type TYPE
      --help            display this help and exit
      --version         output version information and exit
";

const L_OUTPUT: char = '\u{E220}';
const L_TOTAL: char = '\u{E221}';

const DF_LONG: &[LongOpt] = &[
    lo("all", HasArg::No, 'a'),
    lo("block-size", HasArg::Req, 'B'),
    lo("human-readable", HasArg::No, 'h'),
    lo("si", HasArg::No, 'H'),
    lo("inodes", HasArg::No, 'i'),
    lo("local", HasArg::No, 'l'),
    lo("output", HasArg::Opt, L_OUTPUT),
    lo("portability", HasArg::No, 'P'),
    lo("total", HasArg::No, L_TOTAL),
    lo("type", HasArg::Req, 't'),
    lo("print-type", HasArg::No, 'T'),
    lo("exclude-type", HasArg::Req, 'x'),
    lo("sync", HasArg::No, '\u{E222}'),
    lo("no-sync", HasArg::No, '\u{E222}'),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Source,
    FsType,
    ITotal,
    IUsed,
    IAvail,
    IPcent,
    Size,
    Used,
    Avail,
    Pcent,
    File,
    Target,
}

fn field_of(s: &str) -> Option<Field> {
    Some(match s {
        "source" => Field::Source,
        "fstype" => Field::FsType,
        "itotal" => Field::ITotal,
        "iused" => Field::IUsed,
        "iavail" => Field::IAvail,
        "ipcent" => Field::IPcent,
        "size" => Field::Size,
        "used" => Field::Used,
        "avail" => Field::Avail,
        "pcent" => Field::Pcent,
        "file" => Field::File,
        "target" => Field::Target,
        _ => return None,
    })
}

struct DfRow {
    source: String,
    fstype: String,
    total: Option<u64>,
    free: u64,
    avail: u64,
    file: String,
    target: String,
}

fn block_header(b: u64) -> String {
    for (k, u) in [(4u32, 'T'), (3, 'G'), (2, 'M'), (1, 'K')] {
        let p = 1024u64.pow(k);
        if b % p == 0 && b / p < 1024 {
            return format!("{}{}-blocks", b / p, u);
        }
    }
    for (k, u) in [(4u32, "TB"), (3, "GB"), (2, "MB"), (1, "kB")] {
        let p = 1000u64.pow(k);
        if b % p == 0 && b / p < 1000 {
            return format!("{}{}-blocks", b / p, u);
        }
    }
    format!("{b}-blocks")
}

fn drive_row(root: &str, file: &str) -> Option<DfRow> {
    let (source, target) = {
        let b = root.as_bytes();
        if b.len() >= 2 && b[1] == b':' {
            (root[..2].to_string(), format!("/{}", (b[0] as char).to_ascii_lowercase()))
        } else {
            let s = root.trim_end_matches('/').to_string();
            (s.clone(), s)
        }
    };
    let space = win::disk_space(Path::new(root));
    let fstype = win::volume_fs(root).unwrap_or_else(|| "-".into());
    Some(DfRow {
        source,
        fstype,
        total: space.map(|s| s.0),
        free: space.map(|s| s.1).unwrap_or(0),
        avail: space.map(|s| s.2).unwrap_or(0),
        file: file.to_string(),
        target,
    })
}

pub fn df(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "df";
    let mut all = false;
    let mut block: Option<u64> = None;
    let mut human = false;
    let mut si = false;
    let mut inodes = false;
    let mut local = false;
    let mut posix = false;
    let mut print_type = false;
    let mut total = false;
    let mut types: Vec<String> = Vec::new();
    let mut xtypes: Vec<String> = Vec::new();
    let mut output: Option<Vec<Field>> = None;
    let mut g = Getopt::new(args, "aB:hHiklPt:Tx:v", DF_LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 1;
            }
        };
        let v = v.unwrap_or_default();
        match c {
            'a' => all = true,
            'B' => match common::parse_size(&v) {
                Some(n) if n > 0 => {
                    block = Some(n);
                    human = false;
                    si = false;
                }
                _ => {
                    common::err(ctx.stderr, prog, format!("invalid --block-size argument {}", common::squote(&v)));
                    return 1;
                }
            },
            'h' => {
                human = true;
                si = false;
            }
            'H' => {
                si = true;
                human = false;
            }
            'i' => inodes = true,
            'k' => {
                block = Some(1024);
                human = false;
                si = false;
            }
            'l' => local = true,
            'P' => posix = true,
            't' => types.push(v.to_ascii_lowercase()),
            'T' => print_type = true,
            'x' => xtypes.push(v.to_ascii_lowercase()),
            'v' | '\u{E222}' => {}
            L_TOTAL => total = true,
            L_OUTPUT => {
                let list = if v.is_empty() {
                    "source,fstype,itotal,iused,iavail,ipcent,size,used,avail,pcent,file,target".to_string()
                } else {
                    v
                };
                let mut fields = Vec::new();
                for f in list.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    match field_of(f) {
                        Some(x) => {
                            if fields.contains(&x) {
                                common::usage_err(ctx.stderr, prog, format!("option --output: field {} used more than once", common::squote(f)));
                                return 1;
                            }
                            fields.push(x)
                        }
                        None => {
                            common::usage_err(ctx.stderr, prog, format!("option --output: field {} unknown", common::squote(f)));
                            return 1;
                        }
                    }
                }
                output = Some(fields);
            }
            HELP => return common::help(ctx.stdout, DF_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    let custom = output.is_some();
    if custom && (inodes || print_type || posix) {
        common::usage_err(ctx.stderr, prog, "options --output and -i/-P/-T are mutually exclusive");
        return 1;
    }
    let fields = output.unwrap_or_else(|| {
        let mut f = vec![Field::Source];
        if print_type {
            f.push(Field::FsType);
        }
        if inodes {
            f.extend([Field::ITotal, Field::IUsed, Field::IAvail, Field::IPcent]);
        } else {
            f.extend([Field::Size, Field::Used, Field::Avail, Field::Pcent]);
        }
        f.push(Field::Target);
        f
    });
    let block = block.unwrap_or_else(|| {
        if posix {
            return 1024;
        }
        ["DF_BLOCK_SIZE", "BLOCK_SIZE", "BLOCKSIZE"]
            .iter()
            .find_map(|k| ctx.env.iter().rev().find(|(n, _)| n == k).and_then(|(_, v)| common::parse_size(v)))
            .filter(|&n| n > 0)
            .unwrap_or(1024)
    });

    // Collect rows.
    let mut rows: Vec<DfRow> = Vec::new();
    let mut status = 0;
    let ops = g.operands();
    if ops.is_empty() {
        for d in win::drives() {
            if local && win::drive_type(&d) == 4 {
                continue;
            }
            if let Some(r) = drive_row(&d, "-") {
                if r.total.is_none() && !all {
                    continue;
                }
                rows.push(r);
            }
        }
    } else {
        for f in &ops {
            let p = qcore::resolve(ctx.cwd, f);
            if let Err(e) = std::fs::metadata(&p) {
                common::err(ctx.stderr, prog, format!("{}: {}", common::squote(f), qcore::strerror(&e)));
                status = 1;
                continue;
            }
            let d = qcore::display_path(&p);
            let (root, _) = qcore::split_root(&d);
            let root = if root.ends_with('/') { root.to_string() } else { format!("{root}/") };
            match drive_row(&root, f) {
                Some(r) if r.total.is_some() => rows.push(r),
                _ => {
                    common::err(ctx.stderr, prog, format!("{}: {}", common::squote(f), qcore::strerror(&io::Error::last_os_error())));
                    status = 1;
                }
            }
        }
    }
    rows.retain(|r| {
        let t = r.fstype.to_ascii_lowercase();
        (types.is_empty() || types.contains(&t)) && !xtypes.contains(&t)
    });
    if !types.is_empty() && rows.is_empty() && status == 0 {
        common::err(ctx.stderr, prog, "no file systems processed");
        status = 1;
    }
    if total {
        let mut t = DfRow {
            source: "total".into(),
            fstype: "-".into(),
            total: Some(0),
            free: 0,
            avail: 0,
            file: "-".into(),
            target: "-".into(),
        };
        for r in &rows {
            if let Some(x) = r.total {
                t.total = Some(t.total.unwrap_or(0) + x);
                t.free += r.free;
                t.avail += r.avail;
            }
        }
        rows.push(t);
    }

    // Render.
    let header = |f: Field| -> String {
        match f {
            Field::Source => "Filesystem".into(),
            Field::FsType => "Type".into(),
            Field::ITotal => "Inodes".into(),
            Field::IUsed => "IUsed".into(),
            Field::IAvail => "IFree".into(),
            Field::IPcent => "IUse%".into(),
            Field::Size => {
                if human || si {
                    "Size".into()
                } else if posix && block == 1024 {
                    "1024-blocks".into()
                } else {
                    block_header(block)
                }
            }
            Field::Used => "Used".into(),
            Field::Avail => {
                if human || si || custom {
                    "Avail".into()
                } else {
                    "Available".into()
                }
            }
            Field::Pcent => {
                if posix {
                    "Capacity".into()
                } else {
                    "Use%".into()
                }
            }
            Field::File => "File".into(),
            Field::Target => "Mounted on".into(),
        }
    };
    let num = |n: u64| -> String {
        if human || si {
            common::human_size(n, si)
        } else {
            n.div_ceil(block).to_string()
        }
    };
    let cell = |r: &DfRow, f: Field| -> String {
        let used = r.total.map(|t| t.saturating_sub(r.free));
        match f {
            Field::Source => r.source.clone(),
            Field::FsType => r.fstype.clone(),
            Field::ITotal | Field::IUsed | Field::IAvail | Field::IPcent => "-".into(),
            Field::Size => r.total.map(num).unwrap_or_else(|| "-".into()),
            Field::Used => used.map(num).unwrap_or_else(|| "-".into()),
            Field::Avail => r.total.map(|_| num(r.avail)).unwrap_or_else(|| "-".into()),
            Field::Pcent => match used {
                Some(u) if u + r.avail > 0 => {
                    let pct = (u as u128 * 100).div_ceil(u as u128 + r.avail as u128);
                    format!("{pct}%")
                }
                _ => "-".into(),
            },
            Field::File => r.file.clone(),
            Field::Target => r.target.clone(),
        }
    };
    let min_width = |f: Field| -> usize {
        match f {
            Field::Source => 14,
            Field::FsType => 4,
            Field::Target | Field::File => 0,
            Field::Pcent | Field::IPcent => 4,
            _ => 5,
        }
    };
    let left = |f: Field| matches!(f, Field::Source | Field::FsType | Field::File | Field::Target);
    let mut table: Vec<Vec<String>> = Vec::with_capacity(rows.len() + 1);
    table.push(fields.iter().map(|&f| header(f)).collect());
    for r in &rows {
        table.push(fields.iter().map(|&f| cell(r, f)).collect());
    }
    let widths: Vec<usize> = (0..fields.len())
        .map(|i| table.iter().map(|row| row[i].chars().count()).max().unwrap_or(0).max(min_width(fields[i])))
        .collect();
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut text = String::new();
    for row in &table {
        let mut line = String::new();
        for (i, c) in row.iter().enumerate() {
            let last = i + 1 == row.len();
            if i > 0 {
                line.push(' ');
            }
            let len = c.chars().count();
            let pad = widths[i].saturating_sub(len);
            if left(fields[i]) {
                line.push_str(c);
                if !last {
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            } else {
                line.extend(std::iter::repeat_n(' ', pad));
                line.push_str(c);
            }
        }
        let _ = writeln!(text, "{}", line.trim_end());
    }
    if let Err(e) = out.write_all(text.as_bytes()).and_then(|_| out.flush()) {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn set_mtime(p: &Path, secs: i64) {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(meta::unix_systime(secs, 0)).unwrap();
    }

    #[test]
    fn stat_default_layout() {
        let t = TempDir::new("stat1");
        let f = t.write("a.txt", b"hello");
        set_mtime(&f, 1_700_000_000);
        let r = run_in(stat, &["stat", "a.txt"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        let o = r.out();
        let lines: Vec<&str> = o.lines().collect();
        assert_eq!(lines.len(), 8, "{o}");
        assert_eq!(lines[0], "  File: a.txt");
        assert!(lines[1].starts_with("  Size: 5         \tBlocks: 8          IO Block: 4096   regular file"), "{}", lines[1]);
        assert!(lines[2].starts_with("Device: "), "{}", lines[2]);
        assert!(lines[2].contains("\tInode: ") && lines[2].ends_with("Links: 1"), "{}", lines[2]);
        let user = win::user_name();
        let exp = format!("Access: (0644/-rw-r--r--)  Uid: ( 1000/{user:>8})   Gid: ( 1000/{user:>8})");
        assert_eq!(lines[3], exp);
        assert!(lines[4].starts_with("Access: 20"));
        assert_eq!(lines[5], "Modify: 2023-11-14 22:13:20.000000000 +0000");
        assert!(lines[6].starts_with("Change: "));
        assert!(lines[7].starts_with(" Birth: "));
    }

    #[test]
    fn stat_formats() {
        let t = TempDir::new("stat2");
        let f = t.write("b.sh", b"#!/bin/sh\n");
        set_mtime(&f, 1_600_000_000);
        std::fs::create_dir(t.join("d")).unwrap();
        let r = run_in(stat, &["stat", "-c", "%n|%s|%a|%A|%F|%Y|%h|%u|%g|%b|%B|%o", "b.sh", "d"], b"", t.path());
        assert_eq!(r.code, 0);
        let o = r.out();
        let l: Vec<&str> = o.lines().collect();
        assert_eq!(l[0], "b.sh|10|755|-rwxr-xr-x|regular file|1600000000|1|1000|1000|8|512|4096");
        assert!(l[1].starts_with("d|0|755|drwxr-xr-x|directory|"), "{}", l[1]);
        let r = run_in(stat, &["stat", "--printf=%n:%s\\t%04a\\n", "b.sh"], b"", t.path());
        assert_eq!(r.out(), "b.sh:10\t0755\n");
        let r = run_in(stat, &["stat", "-c", "[%-6s][%6s][%.3Y][%#o]", "b.sh"], b"", t.path());
        assert_eq!(r.out(), "[10    ][    10][1600000000.000][4096]\n");
        let r = run_in(stat, &["stat", "-c", "%U %G %x", "b.sh"], b"", t.path());
        assert!(r.out().starts_with(win::user_name()));
        let r = run_in(stat, &["stat", "-t", "b.sh"], b"", t.path());
        let fields: Vec<String> = r.out().split_whitespace().map(|s| s.to_string()).collect();
        assert_eq!(fields.len(), 16);
        assert_eq!(fields[0], "b.sh");
        assert_eq!(fields[1], "10");
        assert_eq!(fields[12], "1600000000");
        std::fs::write(t.join("empty"), b"").unwrap();
        let r = run_in(stat, &["stat", "-c", "%F", "empty"], b"", t.path());
        assert_eq!(r.out(), "regular empty file\n");
    }

    #[test]
    fn stat_errors_and_fs() {
        let t = TempDir::new("stat3");
        let r = run_in(stat, &["stat", "nope"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "stat: cannot statx 'nope': No such file or directory\n");
        let r = run_in(stat, &["stat"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("missing operand"));
        let r = run_in(stat, &["stat", "-f", "."], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out().starts_with("  File: \".\"\n    ID: "));
        assert!(r.out().contains("Block size: 4096"));
        let r = run_in(stat, &["stat", "-c", "%F %a", "/dev/null"], b"", t.path());
        assert_eq!(r.out(), "character special file 666\n");
    }

    #[test]
    fn stat_symlink() {
        let t = TempDir::new("stat4");
        t.write("target", b"abc");
        if win::create_symlink(&t.join("lnk"), std::ffi::OsStr::new("target"), false).is_err() {
            return; // symlinks not permitted on this machine
        }
        let r = run_in(stat, &["stat", "-c", "%N|%F", "lnk"], b"", t.path());
        assert_eq!(r.out(), "lnk -> target|symbolic link\n");
        let r = run_in(stat, &["stat", "-L", "-c", "%F|%s", "lnk"], b"", t.path());
        assert_eq!(r.out(), "regular file|3\n");
    }

    fn tree() -> TempDir {
        let t = TempDir::new("du");
        t.write("top/a", &[b'a'; 100]);
        t.write("top/b", &[b'b'; 5000]);
        t.write("top/sub/c", &[b'c'; 10]);
        t.write("top/sub/deep/d", &[b'd'; 4097]);
        std::fs::create_dir_all(t.join("top/empty")).unwrap();
        t
    }

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(|l| l.to_string()).collect()
    }

    #[test]
    fn du_basic() {
        let t = tree();
        let r = run_in(du, &["du", "top"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        // alloc sizes: a=4K b=8K c=4K d=8K
        let mut l = lines(&r.out());
        let last = l.pop().unwrap();
        assert_eq!(last, "24\ttop");
        l.sort();
        assert_eq!(l, vec!["0\ttop/empty", "12\ttop/sub", "8\ttop/sub/deep"]);
        let r = run_in(du, &["du", "-s", "top"], b"", t.path());
        assert_eq!(r.out(), "24\ttop\n");
        let r = run_in(du, &["du", "-sb", "top"], b"", t.path());
        assert_eq!(r.out(), "9207\ttop\n");
        let r = run_in(du, &["du", "-s", "--apparent-size", "top"], b"", t.path());
        assert_eq!(r.out(), "9\ttop\n");
        let r = run_in(du, &["du", "-sh", "top"], b"", t.path());
        assert_eq!(r.out(), "24K\ttop\n");
        let r = run_in(du, &["du", "-s", "--inodes", "top"], b"", t.path());
        assert_eq!(r.out(), "8\ttop\n");
    }

    #[test]
    fn du_depth_all_total() {
        let t = tree();
        let r = run_in(du, &["du", "-d", "1", "top"], b"", t.path());
        let mut l = lines(&r.out());
        assert_eq!(l.pop().unwrap(), "24\ttop");
        l.sort();
        assert_eq!(l, vec!["0\ttop/empty", "12\ttop/sub"]);
        let r = run_in(du, &["du", "-a", "-b", "top/sub"], b"", t.path());
        let l = lines(&r.out());
        assert_eq!(l, vec!["10\ttop/sub/c", "4097\ttop/sub/deep/d", "4097\ttop/sub/deep", "4107\ttop/sub"]);
        let r = run_in(du, &["du", "-cs", "top/sub", "top/a"], b"", t.path());
        assert_eq!(r.out(), "12\ttop/sub\n4\ttop/a\n16\ttotal\n");
        let r = run_in(du, &["du", "-sb", "--exclude=*.big", "--exclude=b", "top"], b"", t.path());
        assert_eq!(r.out(), "4207\ttop\n");
        let r = run_in(du, &["du", "-b", "-t", "5000", "top"], b"", t.path());
        assert_eq!(r.out(), "9207\ttop\n");
        let r = run_in(du, &["du", "-S", "-b", "top/sub"], b"", t.path());
        assert_eq!(r.out(), "4097\ttop/sub/deep\n10\ttop/sub\n");
        let r = run_in(du, &["du", "-0", "-s", "top/sub"], b"", t.path());
        assert_eq!(r.out, b"12\ttop/sub\0");
    }

    #[test]
    fn du_errors() {
        let t = tree();
        let r = run_in(du, &["du", "missing"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "du: cannot access 'missing': No such file or directory\n");
        let r = run_in(du, &["du", "-as", "top"], b"", t.path());
        assert_eq!(r.code, 1);
        let r = run_in(du, &["du", "-s", "--time", "top"], b"", t.path());
        let o = r.out();
        let parts: Vec<&str> = o.trim_end().split('\t').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2], "top");
        assert_eq!(parts[1].len(), 16);
    }

    #[test]
    fn du_big_parallel_tree_matches() {
        let t = TempDir::new("dubig");
        for i in 0..20 {
            for j in 0..10 {
                t.write(&format!("r/d{i}/e{j}/f"), &[b'x'; 1]);
            }
        }
        let r = run_in(du, &["du", "-b", "r"], b"", t.path());
        let l = lines(&r.out());
        assert_eq!(l.len(), 20 * 10 + 20 + 1);
        assert_eq!(l.last().unwrap(), "200\tr");
        // Every directory line comes after its children.
        for (k, line) in l.iter().enumerate() {
            let p = line.split('\t').nth(1).unwrap();
            for later in &l[k + 1..] {
                let q = later.split('\t').nth(1).unwrap();
                assert!(!q.starts_with(&format!("{p}/")), "{q} after {p}");
            }
        }
        // Deterministic order across runs.
        let r2 = run_in(du, &["du", "-b", "r"], b"", t.path());
        assert_eq!(r.out, r2.out);
    }

    #[test]
    fn df_runs() {
        let (c, o, e) = run(df, &["df"], b"");
        assert_eq!(c, 0, "{e}");
        let l = lines(&o);
        assert!(l[0].starts_with("Filesystem") && l[0].contains("1K-blocks"), "{}", l[0]);
        assert!(l[0].ends_with("Use% Mounted on"));
        assert!(l.len() >= 2);
        let (c, o, _) = run(df, &["df", "-hT", "."], b"");
        assert_eq!(c, 0);
        let l = lines(&o);
        assert_eq!(l.len(), 2);
        assert!(l[0].contains("Type") && l[0].contains("Size") && l[0].contains("Avail"));
        assert!(l[1].ends_with(|c: char| c.is_ascii_lowercase()));
        let (c, o, _) = run(df, &["df", "--output=source,target", "."], b"");
        assert_eq!(c, 0);
        assert!(o.starts_with("Filesystem     Mounted on\n"));
        let (c, _, e) = run(df, &["df", "Z:/definitely/not/here"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("No such file") || e.contains("cannot find"), "{e}");
        let (_, o, _) = run(df, &["df", "-P", "."], b"");
        assert!(o.contains("1024-blocks") && o.contains("Capacity"));
        assert_eq!(block_header(1 << 20), "1M-blocks");
    }
}
