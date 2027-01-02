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
  Studio's `cl`: curl, OpenSSL, SQLite, FFmpeg, qBittorrent, Tenacity...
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

| the same compiler on the same PC, from `configure` to `make install` | qpsh | MSYS2 |
|---|---:|---:|
| curl (gcc) | 67 s | 449 s |
| xz (gcc) | 29 s | 158 s |
| OpenSSL (gcc) | 153 s | 347 s |
| SQLite (gcc) | 42 s | 85 s |
| FFmpeg (Visual Studio) | 111 s | 230 s |

[More numbers](https://github.com/monikapurpl3/qpsh/wiki/Benchmarks): big files, small
commands, and where MSYS2 is faster.

## Install

Get the zip from [the latest
release](https://github.com/monikapurpl3/qpsh/releases/latest), unpack it, and open a
terminal in its folder:

```powershell
.\qpsh.exe --install # And then follow the instructions
qpsh

doas make me a sandwich   # this may not actually work on your machine
```

`--install` puts the commands into `%USERPROFILE%\.qpsh\bin` and prints how to
add that folder to your `PATH`. It needs 64-bit Windows and a processor with AVX2 (Intel
since 2013, AMD since 2015). The program isn't signed, so Windows may warn about it.
[Installing](https://github.com/monikapurpl3/qpsh/wiki/Installing) has the rest: checking
the download, Windows Terminal, removing qpsh, and building it yourself.

## Learn more

* The **[wiki](https://github.com/monikapurpl3/qpsh/wiki)** explains
  everything: [the shell](https://github.com/monikapurpl3/qpsh/wiki/Shell),
  [make](https://github.com/monikapurpl3/qpsh/wiki/Make),
  [organic](https://github.com/monikapurpl3/qpsh/wiki/organic),
  [compilers](https://github.com/monikapurpl3/qpsh/wiki/Native-toolchains),
  [benchmarks](https://github.com/monikapurpl3/qpsh/wiki/Benchmarks),
  [compatibility](https://github.com/monikapurpl3/qpsh/wiki/Compatibility) and
  [security](https://github.com/monikapurpl3/qpsh/wiki/Security).
* **[Why qpsh](https://github.com/monikapurpl3/qpsh/wiki/Why-qpsh)**, and not w64devkit or
  busybox-w32? Or together with them?
* Large examples: [`examples/build-ffmpeg.sh`](examples/build-ffmpeg.sh) builds FFmpeg with
  about 20 libraries, from nothing. [`examples/build-linux.sh`](examples/build-linux.sh) builds a tiny
  Linux kernel with LLVM and starts it in QEMU.
* AI coding agents: [docs/agents.md](docs/agents.md), also printed by
  `qpsh --agent-guide`.

  This project was made in love and hatred towards MSYS2 and POSIX ❤️‍🩹

## Releases

[How they are built](docs/code-signing.md), how to check that, why they aren't signed, and when
qpsh goes online.

## License

[EUPL-1.2](LICENSE)
