# The licences of what qpsh.exe contains, for the archive it's released in.
#
#   qpsh packaging/notices.sh OUTDIR
set -eu
cd "$(dirname "$0")/.."
out=${1:?usage: notices.sh OUTDIR}
rust=$(rustc --print sysroot | tr '\\' /)/share/doc/rust
mkdir -p "$out/licenses"
cp LICENSE "$out/LICENSE"
cp crates/qarchive/vendor/zstd/LICENSE "$out/licenses/zstd.txt"
cp crates/qarchive/vendor/liblzma/COPYING.0BSD "$out/licenses/liblzma.txt"
cp "$rust/COPYRIGHT-library.html" "$out/licenses/rust-library.html"
cp "$rust/licenses/GPL-2.0-only.txt" "$out/licenses/GPL-2.0.txt"
{
  echo "qpsh is licensed under the EUPL-1.2: see LICENSE."
  echo "Its source is at https://github.com/monikapurpl3/qpsh"
  echo
  echo "qpsh.exe also contains:"
  echo
  echo "  zstd, BSD licence                             licenses/zstd.txt"
  echo "  liblzma from XZ Utils, 0BSD                   licenses/liblzma.txt"
  echo "  Rust's standard library, MIT or Apache-2.0,"
  echo "    and what that is made of                    licenses/rust-library.html"
  echo "  pkg.m4 from pkgconf, GPL-2.0-or-later with"
  echo "    an exception for the scripts made with it   licenses/GPL-2.0.txt"
  echo
  echo "pkg.m4 is in the program as its own source text; qpsh hands it to aclocal."
} > "$out/THIRD-PARTY.txt"
