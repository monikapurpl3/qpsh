# Build qpsh with profile-guided optimization: build it with counters, run
# bench/train.sh with that, and build it again with what was counted.
#
#   qpsh bench/pgo.sh [--cpu=NAME] [CARGO BUILD OPTION...]
#
# --cpu=x86-64-v3 builds for every processor with AVX2 (Intel since 2013, AMD
# since 2015) instead of this one's: for programs that others will run.
#
# The result is target/pgo/release/qpsh.exe ($CARGO_TARGET_DIR is
# respected); target/release stays as it is, as Windows can't overwrite a
# qpsh that is running this. bench/pgogaps.py finds what the training lacks.
#
# These builds use Thin LTO: with the profile it gives the same speed as fat
# LTO and builds in half the time. (Without a profile fat LTO is about 1%
# faster, so an ordinary build has that.) For fat LTO here too:
#
#   qpsh bench/pgo.sh --config 'profile.release.lto="fat"'
set -eu
cd "$(dirname "$0")/.."
work=$(cygpath -m "${CARGO_TARGET_DIR:-$PWD/target}")/pgo
flags=target.x86_64-pc-windows-msvc.rustflags

tools=$(rustc --print sysroot | tr '\\' /)/lib/rustlib/x86_64-pc-windows-msvc/bin
if [ ! -f "$tools/llvm-profdata.exe" ]; then
  echo "pgo: getting llvm-profdata (rustup component add llvm-tools)"
  rustup component add llvm-tools
fi
case ${1-} in
--cpu=*)
  cpu=${1#*=}
  shift
  set -- --config "$flags=['-Ctarget-cpu=$cpu']" "$@"
  ;;
esac
build() { cargo build --release -p qpsh --config 'profile.release.lto="thin"' "$@"; }

echo "pgo: 1/3 building with counters"
build --target-dir "$work/count" --config "$flags=['-Cprofile-generate=$work/raw', '--cfg=qpsh_profile']" "$@"
# (Without what cargo's build scripts have counted.)
rm -rf "$work/raw" "$work/run"

# From a folder of its own, under the name it has in real use.
mkdir -p "$work/run/bin"
cp "$work/count/release/qpsh.exe" "$work/run/bin/qpsh.exe"
echo "pgo: 2/3 training"
PATH="$work/run/bin;$PATH" "$work/run/bin/qpsh.exe" bench/train.sh "$work/run/work"
"$tools/llvm-profdata.exe" merge -o "$work/qpsh.profdata" "$work/raw"
n=$("$tools/llvm-profdata.exe" show --all-functions "$work/qpsh.profdata" | grep -c 4qpsh || :)
echo "pgo: counted in $n functions of the shell"
if [ "$n" -lt 100 ]; then
  echo "pgo: the profile isn't qpsh's; not building with it" >&2
  exit 1
fi
rm -rf "$work/raw" "$work/run"

echo "pgo: 3/3 building with the profile"
build --target-dir "$work" --config "$flags=['-Cprofile-use=$work/qpsh.profdata']" "$@"
echo "pgo: done: $work/release/qpsh.exe"
echo "pgo: to use it: $work/release/qpsh.exe --install"
