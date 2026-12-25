`pkg.m4` from [pkgconf](https://github.com/pkgconf/pkgconf) 2.5.1, unchanged:
the autoconf macros (`PKG_CHECK_MODULES`...) that belong to `pkg-config`.
qpsh gives them to `aclocal` (crates/qpsh/src/autoconf.rs). GPL-2.0-or-later,
with an exception for `configure` scripts made with it.
