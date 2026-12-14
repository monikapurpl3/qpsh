# qpsh

A native POSIX environment for Windows. A fast `sh`/`bash`-compatible shell,
GNU-compatible `make`, and the usual userland (coreutils, `grep`, `sed`,
`awk`) in **one executable**. It has no Cygwin/MSYS runtime, no fork
emulation and no package manager. It runs the native Windows tools you
already have: MSVC, clang, Intel oneAPI, CMake, Ninja, Python, Git.

```
$ make -j32
[ 1/48] clang -O2 -c src/lexer.c -o build/lexer.o
[ 2/48] clang -O2 -c src/parser.c -o build/parser.o
...
make: 48 recipes run in 1.84s, up to 32 parallel jobs
```

## Why

MSYS2 and Cygwin emulate `fork()` and a POSIX file system on top of Windows.
Every subshell, every `$(...)` and every pipeline stage pays for that, and
heavy parallel builds (`make -j32`) are fragile. qpsh takes the other route:

* **No fork.** Subshells are copy-on-write clones of the interpreter
  state. Pipeline stages run on threads connected by OS pipes. Builtins and
  the coreutils/grep/sed/awk applets run in-process.
* **Native processes.** External programs start with `CreateProcessW`, and
  each child inherits exactly its three standard handles. That makes
  parallel spawning safe at any job count.
* **Virtual working directory and environment** per interpreter, so any
  number of shells (pipeline stages, make jobs) run concurrently in one
  process.
* **Make in the same process.** `make` recipes written for `/bin/sh` run in
  the embedded interpreter, so there is no shell process per recipe line.

## Performance (vs MSYS2 bash 5.2, same machine)

| workload                               | qpsh   | MSYS2 bash |
|----------------------------------------|--------|------------|
| 2000 × `x=$(echo hi)`                  | 0.07 s | 47.6 s     |
| 500 × `echo … \| { read …; }`          | 0.30 s | 31.9 s     |
| 100k shell function calls              | 1.08 s | 5.2 s      |
| 300k-iteration arithmetic loop         | 0.83 s | 1.59 s     |
| 300 native process spawns              | 4.8 s  | 14.0 s     |

make, against MSYS2's GNU make 4.4.1:

| workload                                              | qpsh make | MSYS2 make |
|-------------------------------------------------------|-----------|------------|
| CMake "Unix Makefiles" project, 48 C files, `-j32`    | 1.30 s    | 4.70 s     |
| same, no-op rebuild                                   | 0.70 s    | 1.20 s     |
| same, one file touched                                | 0.73 s    | 1.86 s     |
| recursive make, 4 sub-makes × 40 jobs of 0.2 s, `-j32`| 1.15 s    | 6.51 s     |
| 5000-target makefile, no-op                           | 0.27 s    | 1.08 s     |

The jobserver kept the recursive build at exactly 32 concurrent jobs.
File times are read a directory at a time (`FindFirstFileExW`), the way
ninja does, instead of one stat per file.

grep, sed and awk are multi-GB/s or several times faster than their MSYS
counterparts on large inputs. See `crates/qtext` and `crates/qawk` for
numbers.

## Tests

```powershell
cargo test --workspace                    # unit tests of every crate
cargo test -p qpsh --test make            # 75 make cases recorded from GNU make 4.4.1
cargo test -p qpsh --test organic         # pkg-config vs pkgconf, prefix activation
```

Re-record the make cases from GNU make (MSYS2) with
`QMAKE_BLESS=C:/msys64/usr/bin/bash.exe cargo test -p qpsh --test make`.

## Installing

Build from source (Rust nightly, MSVC target):

```powershell
cargo build --release -p qpsh
.\target\release\qpsh.exe --install            # → %USERPROFILE%\.qpsh\bin
```

`--install [DIR]` copies `qpsh.exe` and hardlinks `sh.exe`, `make.exe`,
`gmake.exe` and every applet (`ls.exe`, `grep.exe`, …) to it. Native tools
such as CMake or Python that spawn `sh` or `sed` by name will then find them.
Names that would shadow `C:\Windows\System32` tools (`find`, `sort`,
`timeout`, `bash` for WSL, …) are skipped unless you pass `--all`, so cmd
batch files keep working. Inside qpsh the applets are used regardless.

Run `qpsh` in Windows Terminal (the installer prints a profile snippet).

## The shell

POSIX `sh` plus the bash features scripts actually use: arrays and
associative arrays, `[[ ]]` with `=~` and `BASH_REMATCH`, `(( ))`,
`${var//pat/rep}`, `${var^^}`, `${var@Q}`, brace expansion, `local`,
`declare`, process substitution `<(…)` / `>(…)` (named pipes), here-strings,
`mapfile`, `printf -v`, `PIPESTATUS`, `set -o pipefail`, traps,
`getopts`, `select`, job control (`&`, `wait`, `jobs`, `kill`), and `time`.

Interactive use has a line editor with Emacs keys, history with prefix
search (Up/Down), Ctrl-R incremental search, and Tab completion for
commands, files and variables. The default prompt shows the git branch
(`\G`). Startup file: `~/.qpshrc`. History: `~/.qpsh_history`.

### Paths

* Paths display with forward slashes (`C:/Users/me`). `/c/x`,
  `/cygdrive/c/x` and `/mnt/c/x` are accepted, `/tmp` maps to the temp
  directory, and `/dev/null`, `/dev/stdin`, `/dev/stdout` and `/dev/stderr`
  work.
* Arguments to native programs are converted only when unambiguous
  (`/c/x` → `C:/x`, `--prefix=/c/x`, `-I/c/x`). A bare `/c` (as in
  `cmd /c`) is never touched, and `//c` becomes `/c` like on MSYS.
  Set `QPSH_NOARGCONV=1` to disable conversion.
* `PATH` accepts both `;` and `:` separators.
* Output of `$(…)` has CRLF normalised to LF (`QPSH_KEEPCR=1` keeps it).

### Native toolchains without the setup ritual

* `vsenv [arch]` imports the Visual Studio developer environment
  (`vcvarsall.bat`), picking the newest installed instance.
* `oneapi` imports Intel oneAPI (`setvars.bat`).
* `batenv FILE.bat [args]` imports whatever any batch file sets.

Results are cached per batch file, arguments and input environment, so
re-importing takes microseconds instead of seconds. You rarely need to
call these yourself: when `cl`, `link`, `rc`, … are not on `PATH`, or a
native clang needs the MSVC libraries, qpsh loads the MSVC environment
automatically. It does the same with oneAPI for `icx`, `ifx` and friends.
`QPSH_AUTO_ENV=0` turns this off.

Scripts run directly: shebang scripts for `sh`/`bash` run in-process, other
interpreters are found as applets or on `PATH`, `.bat`/`.cmd` go through
cmd with correct quoting, and `.ps1` goes through PowerShell. Command lines
over 32 KB are passed via response files automatically.

## make

`make` is GNU Make 4.4 compatible: all variable flavors and functions
(`call`, `eval`, `foreach`, `let`, `intcmp`, `file`, `shell`, …), target-
and pattern-specific variables, static pattern rules, double-colon rules,
order-only prerequisites, suffix rules, `vpath`, `include` with automatic
remaking and restart, `.ONESHELL`, `.DELETE_ON_ERROR`, `-j`, `-k`, `-n`,
`-q`, `-t`, `-O`, and recursive `$(MAKE)` sharing a GNU-compatible jobserver
(named semaphore). That jobserver also interoperates with `mingw32-make`.

Windows adaptations: `-j` without a number uses all logical CPUs. A target
`foo` is satisfied by `foo.exe`. File names compare case-insensitively.
Makefiles may use CRLF line endings. Drive letters in rules (`C:/out/x.o:`)
work. Default tool variables (`CC`, `CXX`, `AR`, `FC`, …) name tools that
are actually installed: clang, gcc, icx, ifx, llvm-ar, …

It also adds:

* `[n/total]` progress counters on a terminal, with the total estimated up
  front like ninja does. Windows Terminal also shows tab/taskbar progress,
  and the run ends with a one-line summary. `--no-progress` or
  `QMAKE_PROGRESS=0` turns this off.
* When a recipe fails with "command not found", make names the missing
  tool and the installed alternatives (`gcc` missing → `clang, icx; try
  make CC=clang`).
* A missing prerequisite is reported with its dependency chain and
  similarly named files.

## Libraries: organic

qpsh has no package repository of its own. Windows already has native,
MSVC-compatible libraries: vcpkg builds them with your compiler, and
conda-forge (through conda or pixi) ships them prebuilt. What has been
missing is the glue that lets `./configure`, CMake, make and compilers find
them. **organic** is that glue.

When you `cd` into a project, qpsh finds its library prefixes. It looks at
the nearest project first, then the environment:

* `.pixi/envs/<env>` (a pixi project)
* `vcpkg.json` with `vcpkg_installed/<triplet>`, next to it or in a build
  directory such as `build/` or `out/build/<preset>/`
* `CONDA_PREFIX` (an activated conda environment)
* `VCPKG_ROOT/installed/<triplet>` (vcpkg classic mode)
* `ORGANIC_PREFIX` (a `;`-list of your own prefixes)

It then puts their directories in front of `PATH`, `INCLUDE`, `LIB`,
`PKG_CONFIG_PATH` and `CMAKE_PREFIX_PATH`, and takes them out again when
you leave the project. A plain `clang main.c -lz` compiles and links
against the project's zlib with no flags, and CMake's `find_package` and
`pkg_check_modules` find it too.

```
$ cd ~/src/demo
organic: using vcpkg x64-windows
$ organic
vcpkg x64-windows      ./vcpkg_installed/x64-windows  (12 packages, active)
$ organic which zlib
zlib 1.3.1 (vcpkg x64-windows)
  file    ./vcpkg_installed/x64-windows/lib/pkgconfig/zlib.pc
  ...
```

| command | |
|---|---|
| `organic` | the prefixes this directory uses |
| `organic list` | their packages (pkg-config modules) with versions |
| `organic which NAME` | where a package comes from, with its flags |
| `organic env [--sh\|--cmd\|--pwsh]` | the same environment for cmd, PowerShell or CI |

`ORGANIC_AUTO=0` turns automatic activation off.

`pkg-config` (also `pkgconf`) is built in and pkgconf-compatible. It
handles `Requires`/`Requires.private`, `--static`, version checks,
`Provides`, `--msvc-syntax`, `--define-variable` and the `-only-*` queries,
and it matches pkgconf's output on the test suite. As pkgconf does on
Windows, it relocates `prefix` to where the `.pc` file actually is. Its
default search path is the current project's organic prefixes, so it works
without `PKG_CONFIG_PATH`. `qpsh --install` links `pkg-config.exe` so
native CMake and meson use it too.

## Applets

grep/egrep/fgrep, sed, awk (gawk extensions: `gensub`, `asort`,
`PROCINFO["sorted_in"]`, `BEGINFILE`, …) and a broad coreutils set: ls,
cat, cp, mv, rm, mkdir, ln, find, xargs, sort, uniq, cut, tr, head, tail,
wc, diff, sha256sum, date, test, printf, expr, and more. `help` lists
them. `QPSH_NATIVE="ls find"` makes chosen names use the `PATH` program
instead.

## Environment variables

| variable          | effect |
|-------------------|--------|
| `QPSH_NOARGCONV`  | don't convert POSIX paths in native program arguments |
| `QPSH_KEEPCR`     | keep CR in command substitution output |
| `QPSH_NATIVE`     | space-separated applet names to take from `PATH` instead |
| `QPSH_AUTO_ENV=0` | don't auto-load MSVC / oneAPI environments |
| `QPSH_TMP`        | directory used for `/tmp` |
| `QPSHRC`          | interactive startup file (default `~/.qpshrc`) |
| `QMAKE_PROGRESS`  | `0`/`1`: make progress counters off/on |
| `ORGANIC_AUTO=0`  | don't apply project library prefixes on `cd` |
| `ORGANIC_PREFIX`  | extra library prefixes (`;`-list) for organic |

## Layout

| crate          | contents |
|----------------|----------|
| `crates/qpsh`  | the shell: parser, expansion, executor, builtins, Win32 layer, line editor, make host |
| `crates/qcore` | shared applet API (`Ctx`, `Host`), path helpers, glob |
| `crates/qmake` | GNU-compatible make |
| `crates/qutils`| coreutils applets |
| `crates/qtext` | grep and sed |
| `crates/qregex`| POSIX BRE/ERE engine (lazy DFA + Pike VM, SIMD prefilters) |
| `crates/qawk`  | awk |
| `crates/organic` | organic: library prefixes (vcpkg, conda, pixi) and pkg-config |

Everything is written against `std` and the Win32 API directly: there are
no third-party crates.

## License

[EUPL-1.2](LICENSE)
