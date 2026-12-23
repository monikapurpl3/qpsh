# liblzma (vendored)

liblzma from XZ Utils 5.8.5 (the release's xz-5.8.5.tar.gz,
https://github.com/tukaani-project/xz), licensed under 0BSD (see
COPYING.0BSD). Only the library's C sources are here: `liblzma/` and the
tuklib helpers in `common/`. No build scripts from upstream are used;
`crates/qarchive/build.rs` compiles these files directly.

To update: replace these two directories with the same ones from a newer
release tag (not 5.6.0 or 5.6.1) and check the source list in build.rs
against upstream CMakeLists.txt.
