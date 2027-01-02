# Build a tiny Linux kernel on Windows with qpsh and LLVM, and start it in QEMU.
#
#   qpsh examples/build-linux.sh [WORKDIR]
#
# It needs LLVM (clang, ld.lld and the llvm-... tools, https://llvm.org) and, for the programs
# that the kernel's build compiles for itself, Visual Studio or its Build Tools. The kernel's
# source stays as it is: what these programs want from Unix is in examples/linux/host.
# flex and bison come from conda-forge, bc from its source. 32 bits: a 64-bit kernel needs
# objtool, whose build joins objects with `ld -r`, and LLVM's linker can't do that with Windows' objects.
#
# WORKDIR defaults to $TMPDIR/linux-build. It may have no space in its path, and takes 2 GB.
set -e
version=7.3.11
here=$(cd "$(dirname "$0")" && pwd)
W=${1:-${TMPDIR:-/tmp}/linux-build}
mkdir -p "$W"
W=$(cygpath -m "$W")
case $W in *' '*) echo "build-linux.sh: the kernel's makefile takes no folder with a space: $W" >&2; exit 2 ;; esac
command -v clang >/dev/null || PATH="$PATH;C:/Program Files/LLVM/bin"
command -v clang ld.lld llvm-objcopy >/dev/null || { echo "build-linux.sh: LLVM isn't here: https://llvm.org" >&2; exit 2; }
step() { printf '\n=== %s  (%s)\n' "$1" "$(date +%H:%M:%S)"; }
get() { # URL SHA256
  [ -f "${1##*/}" ] || curl -fSL -o "${1##*/}" "$1"
  echo "$2  ${1##*/}" | sha256sum -c --quiet
}
cd "$W"

step "sources"
get https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-$version.tar.xz 8113b22d40f3b971283e134e5c666b3ad7f3874d9c1e9bbc0356ca3ff6cfc65e
get https://ftp.gnu.org/gnu/bc/bc-1.08.2.tar.gz ae470fec429775653e042015edc928d07c8c3b2fc59765172a330d3d87785f86
# (Some of the kernel's files differ only in case. Windows can tell them apart if the folder is
# told to. The tiny kernel needs none of them.)
mkdir -p src
[ -d src/linux-$version ] || fsutil.exe file setCaseSensitiveInfo "$(cygpath -w src)" enable >/dev/null 2>&1 || :
[ -f src/done ] || { tar -xf linux-$version.tar.xz -C src; tar -xf bc-1.08.2.tar.gz -C src; touch src/done; }

step "flex, bison and bc"
[ -f organic.toml ] || echo "[dependencies]" > organic.toml
organic add winflexbison
rm -rf host && cp -r "$here/linux/host" host
flags="-isystem $W/host -include unistd.h -fgnuc-version=4.2.1 -D_CRT_SECURE_NO_WARNINGS -D_CRT_NONSTDC_NO_WARNINGS"
# (Threads are a part of Windows' own library: -lpthread finds an empty one.)
: > empty.c
clang -c empty.c -o empty.o
llvm-ar rc host/pthread.lib empty.o
mkdir -p bin
cat > src/bc-1.08.2/config.h <<'H'
#define __STDC__ 1
#define STDC_HEADERS 1
#define HAVE_STDARG_H 1
#define HAVE_STDLIB_H 1
#define HAVE_STRING_H 1
#define HAVE_UNISTD_H 1
#define HAVE_LIMITS_H 1
#define HAVE_ERRNO_H 1
#define HAVE_ISGRAPH 1
#define PACKAGE "bc"
#define VERSION "1.08.2"
#define PACKAGE_BUGREPORT "bug-bc@gnu.org"
#define BC_COPYRIGHT "Copyright (C) Free Software Foundation, Inc."
#define random rand
#define srandom srand
H
(cd src/bc-1.08.2 && clang -O2 -w $flags -DHAVE_CONFIG_H -I. -Ih -Ibc bc/{main,bc,scan,execute,load,storage,util,global,warranty}.c lib/{number,getopt,getopt1}.c -o ../../bin/bc.exe)
PATH="$W/bin;$PATH"

step "configure"
clang --target=i386-linux-gnu -Os -static -nostdlib -ffreestanding -fno-pic -mno-sse -fuse-ld=lld -o bin/init "$here/linux/init.c"
printf 'dir /dev 0755 0 0\nnod /dev/console 0600 0 0 c 5 1\nfile /init %s 0755 0 0\n' "$W/bin/init" > files
cd src/linux-$version
build() { make LLVM=1 ARCH=i386 HOSTCFLAGS="$flags" HOSTLDFLAGS="-L$W/host" "$@"; }
build -s tinyconfig
# It says nothing and runs nothing. With a serial console and programs:
scripts/config -e PRINTK -e TTY -e SERIAL_8250 -e SERIAL_8250_CONSOLE -e BINFMT_ELF \
  -e BLK_DEV_INITRD --set-str INITRAMFS_SOURCE "$W/files" --set-str LOCALVERSION -qpsh
build -s olddefconfig

step "make"
build -j bzImage
cp arch/x86/boot/bzImage "$W/bzImage"
ls -l "$W/bzImage"

qemu=$(command -v qemu-system-i386 || ls "C:/Program Files/qemu/qemu-system-i386.exe" 2>/dev/null) || { step "done (to start it: QEMU, https://www.qemu.org)"; exit 0; }
step "start it in QEMU"
timeout 60 "$qemu" -kernel "$W/bzImage" -append "console=ttyS0" -display none -serial file:"$W/serial.txt" -no-reboot -net none -m 64
tail -n 12 "$W/serial.txt"
grep -q '^Hello from Linux' "$W/serial.txt"
step "done: $W/bzImage"
