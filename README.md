# qpsh

**A native POSIX environment for Windows**: a `bash`-compatible shell, GNU
`make`, the usual Unix tools and a library manager in one program, with no
MSYS2 or Cygwin underneath.

```
$ organic add zlib libpng
organic: 7 packages (2.9 MB) in .organic/env: 7 added, 0 removed, 0.2s
$ clang main.c $(pkg-config --cflags --libs libpng zlib)
$ ./configure && make -j32
```

* **Fast.** MSYS2 imitates Unix's `fork()` for every little command; qpsh
  runs them inside one process.
* **No setup.** Run `cl`, clang, gcc or Intel's compilers, and their
  environment is loaded when it's needed.
* **Libraries included.** `organic add zlib`, and your compiler, CMake,
  `./configure` and `pkg-config` find it.

FFmpeg 9.1, built with MSVC on 32 threads:

| | qpsh | MSYS2 |
|---|---|---|
| `configure` | 30 s | 107 s |
| `make -j32` | 78 s | 121 s |
| `make`, nothing to do | 0.8 s | 2.9 s |

## Install

There are no ready-made binaries: qpsh is optimized for the exact processor
it's built on. Building your own is easy. With Git, [Rust](https://rustup.rs)
and Visual Studio's C++ tools installed:

```powershell
git clone https://github.com/monikapurpl3/qpsh
cd qpsh
cargo build --release -p qpsh
.\target\release\qpsh.exe --install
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

## License

[EUPL-1.2](LICENSE)
