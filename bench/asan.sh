# Build qpsh with AddressSanitizer, its C libraries too, to run tests and
# bench/fuzzfiles.py with: it stops at the first byte that is read or written
# outside of a block. Needs a nightly Rust and Visual Studio's AddressSanitizer,
# and on a Windows newer than that ASAN_WIN_CONTINUE_ON_INTERCEPTION_FAILURE=1.
#
#   qpsh bench/asan.sh        # -> target/asan/debug/qpsh.exe
set -eu
cd "$(dirname "$0")/.."
work=$(cygpath -m "${CARGO_TARGET_DIR:-$PWD/target}")/asan
command -v cl > /dev/null
cl > /dev/null 2>&1 || :
# (The C runtime as a DLL: Microsoft has no other way.)
export QPSH_ASAN=1 CC=cl
flags="['-Zsanitizer=address', '--cfg=qpsh_asan', '-Ctarget-cpu=x86-64-v3', '-Ctarget-feature=-crt-static', '-Copt-level=1']"
cargo +nightly build -p qpsh --target-dir "$work" --config "target.x86_64-pc-windows-msvc.rustflags=$flags" --target x86_64-pc-windows-msvc
out=$work/x86_64-pc-windows-msvc/debug
cp "$(dirname "$(cygpath -m "$(command -v cl)")")/clang_rt.asan_dynamic-x86_64.dll" "$out/"
echo "asan: $out/qpsh.exe"
