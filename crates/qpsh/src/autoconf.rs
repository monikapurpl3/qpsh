//! autoconf's `configure` scripts on Windows.
//!
//! config.guess calls this system x86_64-pc-mingw64, a name most projects'
//! checks for `mingw32*` don't match. MSYS2 has configure use
//! x86_64-w64-mingw32, MinGW-w64's own triple, through autoconf's site file
//! ($CONFIG_SITE); qpsh does the same.

use crate::shell::ast::Node;
use crate::shell::exec::Shell;
use crate::shell::parser::Parser;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const SITE: &str = r#"# Defaults for autoconf's configure scripts, written by qpsh. Set CONFIG_SITE
# to a file of your own to use that instead.

# The build system: MinGW-w64's triple, as in MSYS2 (config.guess says
# x86_64-pc-mingw64, which few projects know).
if test -z "$build_alias"; then
  case `uname -m` in
  aarch64 | arm64) build_alias=aarch64-w64-mingw32 ;;
  i?86) build_alias=i686-w64-mingw32 ;;
  *) build_alias=x86_64-w64-mingw32 ;;
  esac
fi

# Microsoft's headers go without __STDC__, and autoconf takes that for a
# compiler without any C standard; some projects then stop. An empty value is
# "none needed".
case " `echo "$CC" | tr '\\' /` " in
*[\ /]cl\ * | *[\ /]cl.exe\ *)
  : "${ac_cv_prog_cc_c11=-std:c11}" "${ac_cv_prog_cc_c99=-std:c11}" "${ac_cv_prog_cc_c89=}" ;;
*[\ /]clang* | *[\ /]icx*)
  : "${ac_cv_prog_cc_c11=}" "${ac_cv_prog_cc_c99=}" "${ac_cv_prog_cc_c89=}" ;;
esac

# The tools that are part of qpsh. configure looks for files in $PATH and would
# take Git's or w64devkit's, which start a program each time, and a folder with
# a space in its name ("C:/Program Files/Git/usr/bin/sed") breaks it.
# /usr/bin/NAME is always the command NAME.
test -z "$SED" && : "${ac_cv_path_SED=/usr/bin/sed}" "${lt_cv_path_SED=/usr/bin/sed}"
test -z "$GREP" && : "${ac_cv_path_GREP=/usr/bin/grep}"
test -z "$EGREP" && : "${ac_cv_path_EGREP=/usr/bin/grep -E}"
test -z "$EGREP_TRADITIONAL" && : "${ac_cv_path_EGREP_TRADITIONAL=/usr/bin/grep -E}"
test -z "$FGREP" && : "${ac_cv_path_FGREP=/usr/bin/grep -F}"
test -z "$DD" && : "${ac_cv_path_lt_DD=/usr/bin/dd}"
test -z "$PKG_CONFIG" && : "${ac_cv_path_PKG_CONFIG=/usr/bin/pkg-config}" "${ac_cv_path_ac_pt_PKG_CONFIG=/usr/bin/pkg-config}"
test -z "$PKGCONFIG" && : "${ac_cv_path_PKGCONFIG=/usr/bin/pkg-config}" "${ac_cv_path_ac_pt_PKGCONFIG=/usr/bin/pkg-config}"
: "${INSTALL=/usr/bin/install -c}" "${MKDIR_P=/usr/bin/mkdir -p}"

# LLVM's tools have names of their own (llvm-ar, ld.lld), and configure looks for
# files. The commands ar, ld and so on are there without GNU's as well.
for qpsh_tool in LD:ld NM:nm AR:ar RANLIB:ranlib STRIP:strip OBJDUMP:objdump DLLTOOL:dlltool RC:windres WINDRES:windres; do
  eval "test -z \"\$${qpsh_tool%%:*}\"" || continue
  case `command -v ${qpsh_tool#*:}` in
  *llvm-* | *ld.lld* | */windres-*) eval "${qpsh_tool%%:*}=${qpsh_tool#*:}" ;;
  esac
done

# One that looks for perl: this asks the user whether to get one if there is none,
# now, while configure can still do without.
if test -z "$PERL" && grep '^set dummy perl;' "$0" > /dev/null 2>&1; then
  command -v perl > /dev/null || :
fi

# GNU Autoconf itself: Perl on Windows starts a program without a shell where
# it can, and m4 would get its file names with the quotes around them.
if test "x$PACKAGE_NAME" = "xGNU Autoconf" && test -z "$M4"; then
  M4='/usr/bin/env m4'
fi

# The site files configure reads without CONFIG_SITE.
qpsh_prefix=$prefix
test "x$qpsh_prefix" = xNONE && qpsh_prefix=$ac_default_prefix
for qpsh_site in "$qpsh_prefix/share/config.site" "$qpsh_prefix/etc/config.site"; do
  if test -f "$qpsh_site" && test -r "$qpsh_site"; then
    . "$qpsh_site"
  fi
done
"#;

/// The site file, written when it is missing or from another version.
/// configure splits its path at spaces: a user directory with one is given
/// by its short name, or the file goes to ProgramData.
fn site_file() -> Option<&'static str> {
    static FILE: OnceLock<Option<String>> = OnceLock::new();
    FILE.get_or_init(|| {
        ["LOCALAPPDATA", "ProgramData"].iter().find_map(|v| {
            let dir = PathBuf::from(std::env::var_os(v)?).join("qpsh");
            let file = dir.join("config.site");
            if std::fs::read_to_string(&file).ok().as_deref() != Some(SITE) {
                std::fs::create_dir_all(&dir).ok()?;
                std::fs::write(&file, SITE).ok()?;
            }
            // Nobody else may be able to change it afterwards.
            if !crate::sys::trusted_owner(&dir) || !crate::sys::trusted_owner(&file) {
                return None;
            }
            let mut name = qcore::display_path(&file);
            if name.contains(char::is_whitespace) {
                name = qcore::display_path(&crate::sys::short_path(&file)?);
            }
            (!name.contains(char::is_whitespace)).then_some(name)
        })
    })
    .as_deref()
}

/// pkg-config's macros for autoconf (PKG_CHECK_MODULES), as a folder for
/// aclocal. On Unix they come with pkg-config, which is part of qpsh.
fn macros_dir() -> Option<&'static str> {
    const PKG_M4: &str = include_str!("../../organic/vendor/pkgconf/pkg.m4");
    static DIR: OnceLock<Option<String>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("qpsh").join("aclocal");
        let file = dir.join("pkg.m4");
        if std::fs::read_to_string(&file).ok().as_deref() != Some(PKG_M4) {
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::write(&file, PKG_M4).ok()?;
        }
        Some(qcore::display_path(&dir))
    })
    .as_deref()
}

/// Windows' Perl joins file names with backslashes, which then end up in
/// makefiles and are lost in the shell. This changes them in what its module
/// for file names returns, and in Perl's own name ($^X). No spaces: PERL5OPT
/// is split there.
const SLASHES: &str = r"-MFile::Spec::Win32;BEGIN{local$^W=0;$^X=~y(\\)(/);for(q(_canon_cat),q(catpath)){my$n=qq(File::Spec::Win32::$_);my$f=\&$n;defined(&$n)&&(*$n=sub{my$r=&$f;$r=~y(\\)(/);$r})}}";

/// PERL5OPT for a build with a GNU toolchain, whose files are written for
/// Unix (OpenSSL's Configure refuses to go on otherwise). None when it is
/// set already.
pub fn slashes(old: Option<String>) -> Option<String> {
    match old.filter(|v| !v.is_empty()) {
        Some(v) if v.contains(SLASHES) => None,
        Some(v) => Some(format!("{v} {SLASHES}")),
        None => Some(SLASHES.into()),
    }
}

/// Variables for autotools' own Perl scripts (automake, autoreconf...).
pub fn perl_env(script: &str, get: impl Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    let name = script.rsplit(['/', '\\']).next().unwrap_or(script).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    // automake-1.17 as well.
    let name = name.split_once('-').map_or(name, |(n, _)| n);
    if !matches!(name, "autoconf" | "autoheader" | "autom4te" | "autoreconf" | "autoscan" | "autoupdate" | "ifnames" | "automake" | "aclocal") {
        return Vec::new();
    }
    let macros = macros_dir().and_then(|d| match get("ACLOCAL_PATH").filter(|v| !v.is_empty()) {
        Some(v) if v.contains(d) => None,
        Some(v) => Some(format!("{v};{d}")),
        None => Some(d.to_string()),
    });
    [("PERL5OPT", slashes(get("PERL5OPT"))), ("ACLOCAL_PATH", macros)].into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

/// libtool's function that makes a path absolute knows only those that start with
/// `/`: it puts the working directory before C:/x, which starts with a drive as well,
/// and then takes "/NAME" off the front forever. So every link with -bindir hung.
/// Its own function works on what comes after the drive.
const NORMAL_ABSPATH: &str = r#"func_normal_abspath ()
{
    case $1 in
      [A-Za-z]:[\\/]*) qpsh_path=${1//\\//} ;;
      /*) qpsh_path=$1 ;;
      *) qpsh_path=`pwd`/$1 ;;
    esac
    case $qpsh_path in
      [A-Za-z]:*)
        qpsh_func_normal_abspath "${qpsh_path#??}"
        func_normal_abspath_result=${qpsh_path%"${qpsh_path#??}"}$func_normal_abspath_result ;;
      *) qpsh_func_normal_abspath "$qpsh_path" ;;
    esac
}
"#;

/// What to define instead when a script defines the function `name`: the new body, and
/// the name for the script's own, which is `body`.
pub fn instead_of(name: &str, body: &Node) -> Option<(Arc<Node>, &'static str)> {
    static BODY: OnceLock<Option<Arc<Node>>> = OnceLock::new();
    if name != "func_normal_abspath" || !crate::shell::print::function(name, body).contains("func_normal_abspath_tpath") {
        return None;
    }
    let body = BODY.get_or_init(|| match Parser::new(NORMAL_ABSPATH, 1).parse_next() {
        Ok(Some(Node::FuncDef { body, .. })) => Some(body),
        _ => None,
    });
    Some((body.clone()?, "qpsh_func_normal_abspath"))
}

/// Before `sh` runs the script `src` from the file `name`.
pub fn prepare(sh: &mut Shell, name: &str, src: &str) {
    // libtoolize looks for a file called m4 in $PATH.
    if name.rsplit(['/', '\\']).next() == Some("libtoolize") && sh.get("M4").is_none_or(|v| v.is_empty()) {
        let _ = sh.set_exported("M4", "/usr/bin/env m4".to_string());
    }
    if name.rsplit(['/', '\\']).next() != Some("configure") || sh.get("CONFIG_SITE").is_some_and(|v| !v.is_empty()) {
        return;
    }
    let ours = src.lines().take(12).any(|l| l.contains("Generated by GNU Autoconf"));
    if let Some(f) = ours.then(site_file).flatten() {
        let _ = sh.set_exported("CONFIG_SITE", f.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libtool_paths() {
        let instead = |src: &str| match Parser::new(src, 1).parse_next() {
            Ok(Some(Node::FuncDef { name, body, .. })) => instead_of(&name, &body).is_some(),
            _ => panic!("{src}"),
        };
        assert!(instead("func_normal_abspath () { func_normal_abspath_tpath=$1; }"));
        assert!(!instead("func_normal_abspath () { echo; }") && !instead("f () { func_normal_abspath_tpath=$1; }"));
    }

    #[test]
    fn autotools_perl() {
        let none = |_: &str| None;
        let names = |s: &str| perl_env(s, none).iter().map(|(k, _)| *k).collect::<Vec<_>>();
        assert_eq!(names("C:/x/bin/automake-1.17.exe"), ["PERL5OPT", "ACLOCAL_PATH"]);
        assert_eq!(names("aclocal"), ["PERL5OPT", "ACLOCAL_PATH"]);
        assert!(names("C:/x/Configure").is_empty());
        let set = perl_env("autoconf", |v| Some(if v == "PERL5OPT" { "-w".into() } else { "C:/m".into() }));
        assert!(set[0].1.starts_with("-w -MFile::Spec::Win32;") && set[1].1.starts_with("C:/m;"));
        // Started by another of them.
        assert!(perl_env("autom4te", |v| set.iter().find(|(k, _)| *k == v).map(|(_, x)| x.clone())).is_empty());
    }
}
