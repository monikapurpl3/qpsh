# qpsh

**A native POSIX environment for Windows**, with no MSYS2 or Cygwin
underneath.

qpsh is one executable that gives you:

* a fast `sh`/`bash`-compatible shell
* a GNU-compatible `make`
* coreutils, `grep`, `sed` and `awk`
* the build tools configure scripts expect: `tar`, `gzip`, `xz`,
  `bzip2`, `zstd`, `patch` and `m4` (autoconf runs on it), and `perl`
  from conda-forge on first use when it isn't installed
* **organic**, which gets libraries for your projects

It works with the tools you already have: Visual Studio, clang, Intel
oneAPI, CMake, Ninja, Python and Git.

```
$ organic add zlib libpng
organic: 7 packages (2.9 MB) in .organic/env: 7 added, 0 removed, 0.2s
$ clang main.c $(pkg-config --cflags --libs libpng zlib)
$ make -j32
[ 1/48] clang -O2 -c src/lexer.c -o build/lexer.o
...
make: 48 recipes run in 1.84s, up to 32 parallel jobs
```

## Why

MSYS2 is slow because it emulates Unix `fork()` on Windows, and it gets
flaky under `make -j32`. qpsh doesn't fork at all. Subshells, pipelines
and make recipes run inside one process, and real programs are started the
native way. That makes it much faster:

| | qpsh | MSYS2 |
|---|---|---|
| 2000 command substitutions `$(…)` | 0.07 s | 47.6 s |
| CMake project, 48 files, `make -j32` | 1.3 s | 4.7 s |
| recursive make, 160 jobs, `-j32` | 1.15 s | 6.5 s |

## What you get

* **A shell for real scripts:** POSIX sh plus the bash features scripts
  use (arrays, `[[ ]]`, `local`, process substitution, …). It has a
  comfortable line editor, history search and Tab completion.
* **make that works with Windows:** GNU Make 4.4 compatible, with a shared
  jobserver for `-j`. On a terminal it shows `[n/total]` progress. When a
  tool is missing, it tells you what you have installed instead.
* **No toolchain setup:** run `cl`, `link` or clang and qpsh loads the
  Visual Studio environment by itself; the same goes for Intel oneAPI.
  gcc, llvm-mingw and zig work too, and `organic add gcc gxx` installs gcc.
* **Windows text and paths handled:** UTF-8 throughout (accented and CJK
  file names, a UTF-8 console code page for native programs), and paths
  over 260 characters.
* **Libraries without hunting:** `organic scan` reads a project's build
  files and says which libraries it needs; `organic add zlib` installs
  prebuilt libraries from conda-forge, and has vcpkg build the ones
  conda-forge lacks. Compilers, CMake, `./configure` and `pkg-config` find
  them as soon as you `cd` into the project.

For a real-world check, [`examples/build-ffmpeg.sh`](examples/build-ffmpeg.sh)
builds FFmpeg 9.1 with MSVC, clang or gcc from a clean checkout in a few
minutes. It gets about 20 libraries (x264, x265, SVT-AV1, dav1d, opus,
lame and more) from organic and needs no setup. Against MSYS2 with the same
compiler, `configure` is 2 to 3.5 times faster and `make -j32` 16 to 36%
shorter.

## Install

There are no ready-made binaries, and that's on purpose: qpsh is optimized
for the exact processor it's built on, so a copy from another PC could be
slower or not start at all. Building your own is easy. With Git,
[Rust](https://rustup.rs) and Visual Studio's C++ tools installed:

```powershell
git clone https://github.com/monikapurpl3/qpsh
cd qpsh
cargo build --release -p qpsh
.\target\release\qpsh.exe --install
doas make me a sandwich   # this may not actually work on your machine
```

This puts `qpsh.exe`, `sh.exe`, `make.exe`, `pkg-config.exe` and the other
commands into `%USERPROFILE%\.qpsh\bin`. It also prints how to add that
folder to your `PATH` and how to add qpsh to Windows Terminal.

For a bit more speed, have qpsh measure itself at work and build it again
with the result (a few minutes, about 6% faster on average):

```powershell
.\target\release\qpsh.exe bench/pgo.sh
.\target\pgo\release\qpsh.exe --install
```

## Learn more

The **[wiki](https://github.com/monikapurpl3/qpsh/wiki)** covers the
details:
[the shell](https://github.com/monikapurpl3/qpsh/wiki/Shell),
[make](https://github.com/monikapurpl3/qpsh/wiki/Make),
[organic](https://github.com/monikapurpl3/qpsh/wiki/organic),
[toolchains](https://github.com/monikapurpl3/qpsh/wiki/Native-toolchains),
[all built-in commands](https://github.com/monikapurpl3/qpsh/wiki/Applets),
[benchmarks](https://github.com/monikapurpl3/qpsh/wiki/Benchmarks) and
[development](https://github.com/monikapurpl3/qpsh/wiki/Development).

**AI coding agents** can read [docs/agents.md](docs/agents.md), which
`qpsh --agent-guide` also prints, to learn how to drive qpsh.

## License

[EUPL-1.2](LICENSE)
