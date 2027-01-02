# Instructions for AI agents

* **Using qpsh** to run commands, build software or get libraries on
  Windows: read [docs/agents.md](docs/agents.md). The same text is also
  printed by `qpsh --agent-guide`.
* **Working on qpsh itself**: the rest of this file.

## The project

qpsh (qpsh posix shell) is a native POSIX environment for Windows:
shell, GNU make, coreutils, grep/sed/awk, tar and compressors, patch, m4,
pkg-config, and organic for libraries. It's written in Rust against `std`
and the Win32 API. **Don't add third-party crates**: HTTP goes through
WinHTTP, hashing through CNG, DEFLATE/gzip and bzip2 are in-tree.

**Never ship a tool that is slower or worse than the one it replaces.**
Where our own implementation can't match the reference, vendor the
reference library's C sources instead (FOSS licence compatible with
EUPL-1.2) and compile them from `build.rs`: liblzma (xz, 0BSD) and zstd
(BSD) live in `crates/qarchive/vendor`. Copy only the library sources,
never run upstream build scripts, and keep the version in the vendor
README. `build.rs` uses `$CC`, else clang-cl, else MSVC's cl.exe, and
finds Visual Studio through the installer's instance records (vswhere is
not used: it is unreliable).

| crate | contents |
|---|---|
| `crates/qpsh` | shell (parser, expansion, executor, builtins), Win32 layer, line editor, make host, installer |
| `crates/qcore` | applet API (`Ctx`, `Host`), paths, glob, DEFLATE/CRC-32, gzip framing, SHA-256 |
| `crates/qmake` | GNU make |
| `crates/qutils` | coreutils, gzip, everyday tools (less, file, tree, iconv...) |
| `crates/qtext` | grep, sed |
| `crates/qregex` | POSIX regex engine |
| `crates/qawk` | awk |
| `crates/qarchive` | tar, xz/lzma (liblzma), zstd (libzstd), bzip2 |
| `crates/qdev` | patch, m4 |
| `crates/organic` | prefixes, pkg-config, conda-forge client, vcpkg/pixi backends, the search for libraries that neither has and their builds (`sources.rs`, `source.rs`; no recipes or lists of our own) |

Applets are `fn(&[String], &mut qcore::Ctx) -> i32`. Use `Ctx` for stdio,
the working directory and the environment, never process globals: qpsh
runs many shells in one process at once. A process environment variable
read with `std::env::var` is not what the user set with `export`.

## Build and test

```powershell
cargo build --release -p qpsh
cargo test --workspace
cargo test -p qpsh --test make            # 107 cases recorded from GNU make 4.4.1
cargo test -p qpsh --test organic         # pkg-config vs pkgconf, prefix activation
```

* Every build is for x86-64-v3 (`.cargo/config.toml`): AVX2 may be used everywhere, and
  what newer processors have only after `is_x86_feature_detected!`.
* `.github/workflows/release.yml`, started by hand, builds qpsh with a profile, tests it and
  makes the draft of a release with the version of `Cargo.toml` and its part of
  `CHANGELOG.md`. Publishing the draft is for the project's owner. `packaging/` has what
  goes into the archive.
* If a qpsh you built is running, Windows can't overwrite it: build into
  another folder with `CARGO_TARGET_DIR`.
* Keep the build at **zero warnings**.
* Re-record expected output with the reference tools from MSYS2 (only
  used for testing):

  ```powershell
  $env:QMAKE_BLESS = 'C:/msys64/usr/bin/bash.exe'; cargo test -p qpsh --test make
  $env:ORGANIC_BLESS = 'C:/msys64/usr/bin/bash.exe'; cargo test -p qpsh --test organic
  ```

* `qpsh bench/pgo.sh` builds with profile-guided optimization and Thin LTO
  into `target/pgo/release`. Its training, `bench/train.sh`, should run
  every tool and every kind of shell operation for a moment: what it never
  runs gets slower. `bench/pgogaps.py` compares the training with VTune
  hot spots from real work. An ordinary build uses fat LTO.
* Speed against MSYS2: `python -I bench/commands.py --help`. It times every
  command and shell operation on the same inputs in both and flags what
  is `SLOWER` or gives different output. Run it after changing a tool.
* `python -I bench/throughput.py --help` does the same for files of 2 GiB, where
  only the tool's own speed counts. Small calls (`bench/small.py`) mostly measure MSYS2's
  process start: don't quote them as a tool's speed. Both give ranges, from the slowest run
  to the fastest: publish those, not the best run, and compare with a current MSYS2.
* The benchmarks keep to the processor's fast cores (`bench/cores.py`): on the slow ones, where
  Windows puts background work now and then, everything takes twice as long. For your own
  measurements: `python -I bench/cores.py COMMAND ...`.
* `python -I bench/fuzz.py --help` gives `sort`, `sed`, `grep` or `awk` random input
  and options, or the shell random scripts, and compares it with the reference, MSYS2's or a Linux PC's over
  ssh. `python -I bench/fuzzfiles.py` checks `tar` and the compressors against
  Python's, damaged and hostile archives included. Speed tests don't find wrong
  output: run these after changing how a tool works.
* `python -I bench/profile.py --help` shows with VTune where the time goes in each part, in
  qpsh and in MSYS2. `python -I bench/kernel.py --help` does the same with Windows Performance
  Recorder for what is below: the kernel, DLLs, and what Defender's file filter holds up.
* After changing make, run GNU make's own test suite as well, `conformance/make.sh`: 1,379 of 1,392 checks
  pass with GNU make 4.4.1 on Windows and with ours.
* Run test suites of others, and all that could get out of hand, with
  `python -I bench/guard.py COMMAND ...`: it caps memory, processes and time.
* When a release is published, `.github/workflows/history.yml` writes the wiki page "Version history"
  from `CHANGELOG.md` (`packaging/history.sh`). The first paragraph of a version there is its line in the
  page's table.
* `.github/workflows/projects.yml` builds the 40 projects of
  `tests/projects/build.sh` on GitHub after each push and writes the wiki page "Projects".
* The real-world checks need network access and take a few minutes:
  `qpsh examples/build-ffmpeg.sh msvc` (also `clang` and `gcc`), `qpsh examples/build-linux.sh`, and
  `qpsh tests/projects/build.sh gcc` (also `clang` and `cl`), which builds 40
  projects such as curl, OpenSSL, SQLite and libvpx from their releases.

## How to change things

* **Compatibility is the spec.** Match GNU make, bash, coreutils and
  pkgconf: messages, exit codes and edge cases. When behaviour is unclear,
  run the reference tool and compare. For make, add a case to
  `crates/qmake/tests/cases.txt` and re-record it.
* **No hoops for users.** When a real project fails (a missing
  environment, a library naming quirk, a packaging split), fix qpsh or
  organic so it works, not the script that hit it. Add a test for it.
* **Windows specifics** live in qpsh, not in scripts:
  * path conversion: `crates/qpsh/src/shell/lookup.rs`
  * toolchain loading: `crates/qpsh/src/envimport.rs`
  * environment activation: `organic_refresh`
* User documentation: a short `README.md`, the details in the GitHub
  wiki (`qpsh.wiki.git`), and `docs/agents.md` for agents. Update them
  when behaviour changes, and check every claim by running it.
* Commit messages: a summary line, then what changed and why.
