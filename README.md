# qpsh (qpsh POSIX Shell / formerly Quick POSIX Shell)

**Unix builds on Windows that just work**: a `bash`-compatible shell, GNU
`make`, the usual Unix tools and a library manager in one native program, with no
MSYS2 or Cygwin underneath.

[![Projects](https://github.com/monikapurpl3/qpsh/actions/workflows/projects.yml/badge.svg)](https://github.com/monikapurpl3/qpsh/wiki/Projects)

```
$ organic add zlib libpng
organic: 7 packages (2.9 MB) in .organic/env: 7 added, 0 removed, 0.2s
$ clang main.c $(pkg-config --cflags --libs libpng zlib)
$ ./configure && make -j32
```

* **Builds real projects** as their own instructions say, with gcc, clang or Visual
  Studio's `cl`: curl, OpenSSL, SQLite, libvpx, FFmpeg...
  [The table](https://github.com/monikapurpl3/qpsh/wiki/Projects) is made anew with
  every change.
* **No setup.** Run `cl`, clang, gcc or Intel's compilers, and their
  environment is loaded when it's needed.
* **Libraries included.** `organic add zlib`, and your compiler, CMake,
  `./configure` and `pkg-config` find it.
* **At home on Windows.** qpsh isn't a system of its own like MSYS2: it makes Unix
  builds work with the compilers, conda-forge, vcpkg and tools that Windows
  already has. [What it is, and what it
  isn't](https://github.com/monikapurpl3/qpsh/wiki#what-it-is-and-what-it-isnt)
* **Good for AI agents.** One program that runs the bash they write anyway and says
  what to do when something is missing, with [a guide](docs/agents.md) for them.
* **Fast.** MSYS2 imitates Unix's `fork()` for every little command; qpsh
  runs them inside one process.

| the same compiler on the same PC (32 threads) | qpsh | MSYS2 |
|---|---:|---:|
| FFmpeg 9.1 (MSVC): `configure` | 30 s | 107 s |
| FFmpeg: `make -j32` | 78 s | 121 s |
| FFmpeg: `make`, nothing to do | 0.8 s | 2.9 s |
| xz 5.8 (gcc): `configure` | 17 s | 122 s |

[More numbers](https://github.com/monikapurpl3/qpsh/wiki/Benchmarks): big files, small
commands, and where MSYS2 is faster.

## Install

There are no ready-made binaries: qpsh is optimized for the exact processor
it's built on. Building your own is easy. With Git, [Rust](https://rustup.rs)
and Visual Studio's C++ tools installed:

```powershell
git clone https://github.com/monikapurpl3/qpsh
cd qpsh
cargo build --release -p qpsh
.\target\release\qpsh.exe --install # And then follow the instructions
qpsh

doas make me a sandwich   # this may not actually work on your machine
```

`--install` puts the commands into `%USERPROFILE%\.qpsh\bin` and prints how to
add that folder to your `PATH`.
[Installing](https://github.com/monikapurpl3/qpsh/wiki/Installing) has the
rest, such as Windows Terminal and a build that is 5 to 6% faster still.

## Learn more

* The **[wiki](https://github.com/monikapurpl3/qpsh/wiki)** explains
  everything: [the shell](https://github.com/monikapurpl3/qpsh/wiki/Shell),
  [make](https://github.com/monikapurpl3/qpsh/wiki/Make),
  [organic](https://github.com/monikapurpl3/qpsh/wiki/organic),
  [compilers](https://github.com/monikapurpl3/qpsh/wiki/Native-toolchains),
  [benchmarks](https://github.com/monikapurpl3/qpsh/wiki/Benchmarks),
  [compatibility](https://github.com/monikapurpl3/qpsh/wiki/Compatibility) and
  [security](https://github.com/monikapurpl3/qpsh/wiki/Security).
* [`examples/build-ffmpeg.sh`](examples/build-ffmpeg.sh) builds FFmpeg with
  about 20 libraries, from nothing, in a few minutes.
* AI coding agents: [docs/agents.md](docs/agents.md), also printed by
  `qpsh --agent-guide`.

  This project was made in love and hatred towards MSYS2 and POSIX ❤️‍🩹

## License

[EUPL-1.2](LICENSE)
