# Instructions for AI agents

* **Using qpsh** to run commands, build software or get libraries on
  Windows: read [docs/agents.md](docs/agents.md). The same text is also
  printed by `qpsh --agent-guide`.
* **Working on qpsh itself**: the rest of this file.

## The project

qpsh is a native POSIX environment for Windows: shell, GNU make,
coreutils, grep/sed/awk, gzip, pkg-config, and organic for libraries.
It's written in Rust against `std` and the Win32 API only. **Don't add
third-party crates**: HTTP goes through WinHTTP, hashing through CNG, and
compression (DEFLATE, zstd, bzip2) is implemented in-tree.

| crate | contents |
|---|---|
| `crates/qpsh` | shell (parser, expansion, executor, builtins), Win32 layer, line editor, make host, installer |
| `crates/qcore` | applet API (`Ctx`, `Host`), paths, glob, DEFLATE/CRC-32 |
| `crates/qmake` | GNU make |
| `crates/qutils` | coreutils, gzip |
| `crates/qtext` | grep, sed |
| `crates/qregex` | POSIX regex engine |
| `crates/qawk` | awk |
| `crates/organic` | prefixes, pkg-config, conda-forge client, vcpkg/pixi backends |

Applets are `fn(&[String], &mut qcore::Ctx) -> i32`. Use `Ctx` for stdio,
the working directory and the environment, never process globals: qpsh
runs many shells in one process at once. A process environment variable
read with `std::env::var` is not what the user set with `export`.

## Build and test

```powershell
cargo build --release -p qpsh
cargo test --workspace
cargo test -p qpsh --test make            # 75 cases recorded from GNU make 4.4.1
cargo test -p qpsh --test organic         # pkg-config vs pkgconf, prefix activation
```

* If a qpsh you built is running, Windows can't overwrite it: build into
  another folder with `CARGO_TARGET_DIR`.
* Keep the build at **zero warnings**.
* Re-record expected output with the reference tools from MSYS2 (only
  used for testing):

  ```powershell
  $env:QMAKE_BLESS = 'C:/msys64/usr/bin/bash.exe'; cargo test -p qpsh --test make
  $env:ORGANIC_BLESS = 'C:/msys64/usr/bin/bash.exe'; cargo test -p qpsh --test organic
  ```

* The real-world check is `qpsh examples/build-ffmpeg.sh msvc` (and
  `clang`). It needs network access and takes a few minutes.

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
