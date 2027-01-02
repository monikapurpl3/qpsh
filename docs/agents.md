# Using qpsh: a guide for AI agents

qpsh is a native POSIX environment for Windows. It gives you a fast
`sh`/`bash`-compatible shell, GNU make, coreutils, grep, sed, awk, tar,
gzip, xz, bzip2, zstd, patch, m4, pkg-config, and **organic**, which gets
C/C++ libraries. It has no MSYS2 or Cygwin underneath, and it uses the
toolchains already installed (Visual Studio, clang, gcc, Intel oneAPI,
CMake, Python, Git).

When a task needs Unix tools, a `./configure` script, a Makefile, or
compiling C/C++ on Windows, run it through qpsh. Don't install MSYS2
packages, and don't set up Visual Studio environments by hand.

## Is it there?

```powershell
qpsh --version                      # qpsh 0.3.0 (x86_64-pc-windows-msvc, COMMIT)
```

The usual install folder is `%USERPROFILE%\.qpsh\bin`. It also contains
`sh.exe`, `make.exe`, `pkg-config.exe` and `organic.exe`. Inside qpsh,
`$QPSH` holds the path of `qpsh.exe`. `qpsh --agent-guide` prints this
guide.

## Running commands

Every `qpsh` invocation is a fresh shell. The working directory and
variables don't carry over to the next call, so chain steps with `&&` or
put them in a script.

A program can also keep one shell open: start `qpsh` with pipes and write
commands to its standard input. Each runs as soon as it is complete, and the
folder and variables stay. A mark after each tells where its output ends:

```python
import subprocess
sh = subprocess.Popen(["qpsh"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

def run(command):
    sh.stdin.write(f'{command}\necho "=end= $?"\n')
    sh.stdin.flush()
    out = []
    for line in sh.stdout:
        if line.startswith("=end="):
            return "".join(out), int(line.split()[1])
        out.append(line)

run("cd src; x=5")
run("pwd; echo $x")     # ('C:/project/src\n5\n', 0)
```

What reads standard input there reads the commands after it, as in bash: give
such a program `< /dev/null`.

**From PowerShell**, use single quotes so PowerShell leaves `$` alone.
Double quotes inside work as written:

```powershell
qpsh -c 'cd src && make -j && ./app.exe --help'
qpsh -c 'grep -rn "TODO" --include="*.c" . | head -20'
$LASTEXITCODE                       # the shell's exit status
```

**Several lines:** write a `.sh` file and run `qpsh build.sh args…`, or pipe
a here-string:

```powershell
@'
set -euo pipefail
for f in *.txt; do wc -l "$f"; done
'@ | qpsh
```

**From cmd:** `qpsh -c "make -j && echo done"`, using double quotes outside
and single quotes inside.

**From Git Bash:** `qpsh -c '…'` works. Git Bash rewrites `/c/…` style
arguments to `C:/…` before qpsh sees them, which is harmless.

Errors look like bash's, `qpsh: line 3: foo: command not found`, with exit
status 127. `set -e`, `set -u`, `set -o pipefail` and traps all work.

## Paths

* qpsh prints `C:/Users/me/project` with forward slashes. It accepts
  `C:\x`, `C:/x`, `/c/x`, `/cygdrive/c/x` and `/mnt/c/x`.
* `/tmp` is the Windows temp folder; `/dev/null`, `/dev/stdin`,
  `/dev/stdout` and `/dev/stderr` work.
* Arguments passed to native programs are converted only when that is
  unambiguous (`/c/x` → `C:/x`, `-I/c/x`, `--prefix=/c/x`). `cmd /c …`
  is left alone.
* `cygpath -w|-u|-m PATH` converts explicitly.
* The file system is case-insensitive. Quote paths that contain spaces
  (`"C:/Program Files/…"`).
* `$(…)` removes the CR from CRLF output of native programs.
* `sed`, `grep` and `awk` take CR LF for a line end, as MSYS2's do: `$` matches at the end of
  what Windows programs write. A pattern that looks for `\r` still finds one, `sed -i` keeps
  the line ends a file has (`sed -i 's/\r$//'` turns them into LF), and `sed -b`, `grep -U` or `awk -v BINMODE=3` leave all as it is.
  `cut`, `sort`, `head` and the rest keep the CR.
* `$PATH` is a `;`-separated list of Windows paths with forward slashes
  (`C:/Windows/System32;…`), and `PATH_SEPARATOR` is `;`. Native programs
  get the usual Windows form.

## Text, file names and long paths

* Text is UTF-8: file names, arguments, variables, and what the tools
  read and write. Names like `čćž.txt`, `日本語.c` or emoji work in globs,
  `ls`, `find`, `tar`, `make` and with native programs.
* Text operations count characters: `${#x}`, `${x:1:2}`, `cut -c`, awk's
  `length` and `substr`, `.` in sed and grep. `fold`, `wc -L` and `ls`
  columns count display width (CJK and emoji take two columns).
  `printf '%5s'` pads by bytes, as in bash. `${x^^}`, awk's `toupper` and
  sed's `\U` convert character by character, so `ß` stays `ß`. `tr čć cC`
  works on characters (GNU tr works on bytes and garbles them); `tr`'s
  classes such as `[:upper:]` are ASCII, as in GNU.
* While qpsh runs, the console uses the UTF-8 code page (`chcp 65001`);
  the previous one is restored when qpsh exits. Native programs that
  write through the console code page (cmd, C programs) then produce
  UTF-8, in pipes too. `QPSH_UTF8_CONSOLE=0` leaves the code page alone.
  Text sent to the console that isn't UTF-8 is shown as the ANSI code
  page (`é` from an older program, not `�`).
* `/dev/clipboard` reads and writes the clipboard's text. It is the
  user's own clipboard: write to it only when asked.
* Programs that read their command line in the ANSI code page (findstr,
  some older tools) get characters outside it replaced (`č` becomes `c`
  in code page 1252): Windows converts it for them. Programs that read
  the Unicode command line (cmd, MSVC, most current tools) get it intact.
* Scripts saved with a UTF-8 byte order mark, or as UTF-16 (the `>` of
  Windows PowerShell 5), run as written. Makefiles and the files given to
  `awk -f` and `sed -f` may have the mark too.
* Paths over 260 characters work in qpsh and its tools (make, tar, find,
  cp, chmod…). Windows keeps a program's working directory in at most 258
  characters, so qpsh starts a native program in a longer directory by
  its 8.3 short name; on a drive without short names (the default except
  on the system drive) it says so instead of running the program. Whether
  a native program can open long paths itself depends on the program and
  on Windows' `LongPathsEnabled` setting.
* File names that aren't valid Unicode (an unpaired UTF-16 surrogate,
  which NTFS allows but normal programs don't create) show as `�` and
  can't be opened by name; `rm -r` on their directory removes them.

## Commands

Coreutils, grep/egrep/fgrep, sed, awk, make, tar, gzip/gunzip/zcat,
xz/unxz/xzcat/lzma, bzip2/bunzip2/bzcat, zstd/unzstd/zstdcat, patch, m4,
pkg-config and organic are built in. They run inside the shell, which is
much faster than starting processes, so prefer them in loops. Two ways to
inspect what exists:
- `help` lists everything that is built in.
- `type NAME` shows what a name resolves to.

Everything else comes from `PATH` as usual: python, git, cmake, ninja,
node, cargo. `.bat`, `.cmd` and `.ps1` files run directly.

`perl` is used if it is installed. If not, qpsh asks at a terminal whether to get
it from conda-forge into organic's global environment. Without a terminal, as for
you, it says that `organic add -g perl` does that, and the script fails: run
that if the user agrees. (`QPSH_AUTO_PERL=1` gets it without asking, `0` never
asks.) A `configure` that looks for perl asks when it begins, and can go on
without one. Perl's
`system()`, backticks and pipes run in qpsh when the command has a
redirection or a pipe (`PERL5SHELL`), and so do scripts; without one, Windows
perl splits the command at spaces itself. When perl `exec`s a program, qpsh
waits for that program.

Inside qpsh, `find`, `sort` and `timeout` are the POSIX versions, not
Windows' own. `link` is MSVC's linker once Visual Studio is loaded.

`doas COMMAND` runs a command as administrator: a Windows consent prompt
opens on the user's screen and the command waits for the answer. Ask the
user before you use it. `doas -n COMMAND` fails instead of asking (status
1) unless the shell is elevated already.

## Compilers: just run them

Run `cl`, `link`, `clang`, `clang-cl`, `lld-link`, `icx` or `ifx`
directly. qpsh loads the Visual Studio or oneAPI environment the first
time one of them is needed, and prints one line to stderr:

```
qpsh: loaded the MSVC x64 environment for 'cl' (set QPSH_AUTO_ENV=0 to disable)
```

The same goes for clang, flang and nvcc, which need MSVC's libraries, and
for Intel's compilers (oneAPI). This works in make recipes, for `command
-v cl`, `which cl`, and for wrappers such as `ccache cl`. Never run `vcvarsall.bat` or
set `INCLUDE`/`LIB` by hand. To load explicitly, use `vsenv` (MSVC, x64 by
default) or `oneapi`.

To choose the compiler, tell the build as usual: `./configure CC=clang
CXX=clang++`, `CC=cl CXX=cl`, FFmpeg's `--toolchain=llvm` or `--toolchain=msvc`.
clang for Windows links with Microsoft's kind of linker; qpsh translates the GNU
linker options that `configure` and libtool give it (`-Wl,--out-implib`,
`-Wl,--gc-sections`, `-lm`).

## Libraries: organic

Run organic from the project root:

```sh
organic scan                        # what the project's build files ask for
organic search png                  # what exists, and where
organic add zlib libpng "openssl>=3"
organic                             # which library prefixes are active here
pkg-config --cflags --libs libpng zlib
organic tree                        # what is installed here and what it needs
organic report sbom.cdx.json        # an SBOM; also .spdx.json, .json, .html, .dot, .mmd
```

* `organic scan [DIR]` reads the build files (CMakeLists.txt and
  `*.cmake`, meson.build, configure.ac, a hand-written configure, and
  makefiles when there is no other build system) without running them.
  It lists each library with whether it is required or behind an option
  (`[--enable-libx264]`, `[-Dglib=enabled]`, `[WITH_OPUS]`), whether it
  is already here, and the package `organic add` would install. `organic
  scan --add` installs the missing required ones, after asking: what a scan
  finds is a guess. Unix-only libraries
  (ALSA, X11...) and programs the build looks for are listed apart.

* **organic asks before it builds a library on this PC**: with `add`, `sync`,
  `update` and `scan --add` it shows all libraries at once, where each comes
  from and what needs it. Your terminal is most likely none, so there it
  changes nothing, ends with status 1 and names `--yes`. Show that list to the
  user and add `--yes` only after they agreed; "Did you mean ...?" in it means
  a typo. Ready-made libraries from conda-forge need no question.
* `organic add` writes `organic.toml` and `organic.lock`; commit both.
  Packages go into `.organic/env`, which ignores itself in git. `organic
  sync` recreates exactly what the lock lists.
* Inside qpsh, the environment is active as soon as you are in the
  project: in the same session after `organic add`, and in any later `qpsh`
  started in that folder. Compilers, `pkg-config`, CMake and
  `./configure` find the libraries with no flags.
* Using a library from PowerShell or cmd, outside qpsh:

  ```powershell
  qpsh -c 'organic env --pwsh' | Invoke-Expression    # PowerShell
  ```
  ```bat
  qpsh -c "organic env --cmd" > "%TEMP%\oenv.bat" && call "%TEMP%\oenv.bat"
  ```

* Libraries follow the compiler. organic looks at `ORGANIC_TOOLCHAIN`,
  then `CC`, `CXX` and `FC`, then `organic.toml` (`organic toolchain gnu` sets
  it for the project: `msvc`, `gnu`, `llvm-mingw` or `zig`), and otherwise
  takes MSVC if Visual Studio is installed. C libraries are the same for
  all. C++ libraries for gcc, llvm-mingw and zig are **built from source**
  by vcpkg with that compiler: seconds for small ones, an hour or more for
  Qt, OpenCV or Boost. `organic` lists what isn't built yet, `organic
  sync` builds it.
* No gcc? `organic add gcc gxx` installs one in the project (`gfortran`
  for Fortran), with binutils (`ar`, `windres`, `strip`).
* pkg-config also finds conda packages that ship no `.pc` file (lame,
  zimg, bzip2, snappy), and writes paths that contain spaces as short
  names (`C:/PROGRA~1`), so `$(pkg-config --libs x)` needs no quoting.
* Libraries that are installed on the PC already (Qt, Boost, an SDK, with CMake
  or pkg-config files) are used as they are: `organic add` says so, and
  `.organic/installed` has the folders. `--conda`, or `ORGANIC_INSTALLED=0` in
  the environment, gets them from conda-forge instead. If the project asks for a newer version, organic gets one.
* A library conda-forge doesn't have (fdk-aac, for example) goes in
  the `[vcpkg]` section of `organic.toml`, if vcpkg is installed (Visual
  Studio's copy counts). vcpkg builds it from source into
  `.organic/vcpkg`, and the result is part of the project's environment
  like the rest. `organic add --vcpkg NAME` chooses vcpkg on purpose.
  The vcpkg baseline is recorded in `organic.lock`, so `organic sync`
  builds the same versions; `organic update` moves to vcpkg's newest.
* `organic add 'portaudio[asio]'` asks vcpkg for a library with an optional
  part, written as vcpkg does.
* In a project with `vcpkg.json`, `organic add` uses vcpkg alone if vcpkg
  was used there before (`vcpkg_installed`) or with `--vcpkg`. Otherwise it
  leaves that file as it is and makes an `organic.toml`, so that only what
  isn't ready-made is built. In a project with `pixi.toml`, it uses pixi.
* A library that is in neither is looked for in the project's own build
  files (FetchContent, Meson wraps), in ConanCenter, and in the lists of
  xmake, Homebrew and Debian, which name each project's source and its
  SHA-256. `organic add NAME` says where it found it, builds it here into
  `.organic/source` with its own CMake, Meson, configure or make, and pins it
  in the `[source]` section. If nobody lists it, `organic search NAME` shows
  GitHub's matches; `organic add https://github.com/OWNER/NAME` (or the address
  of a `.tar.gz`) builds that one. That runs the build files of whoever made
  it: don't add an address the user hasn't seen. A library
  written for Unix may only build with `CC=gcc`; organic says so.
* Tools go global: `organic add -g ninja nasm bison flex`.
* `organic add autoconf automake libtool` gets GNU's own (and a perl), so
  `autoreconf -fi && ./configure` works on a checkout without `configure`.
* Downloads are checked against the SHA-256 in the channel's index and in
  `organic.lock`; packages aren't signed.
* A project's folders go in front of `PATH` on `cd`, but only those organic
  made on this PC. For a `.organic`, `.pixi` or `vcpkg_installed` from
  elsewhere qpsh says `organic: not using ...`. `organic allow` in the
  project uses it from then on. That lets the project's programs replace the
  user's, so don't run it unasked: tell the user, or delete `.organic`
  and let `organic sync` make a new one.
* Python packages are refused: use pip or uv.
* organic adds the `-devel` package by itself when a library ships its
  headers separately, and makes `-lfoo` find `libfoo.lib`.

## make, CMake, configure

* `make` is GNU make 4.4. `make -j` uses all CPUs, and recursive makes
  share the job limit. Archive members (`lib.a(x.o)`) work, also with `-j`;
  with your own `ARFLAGS` include `U` (`rvU`), or MinGW's and LLVM's `ar`
  leave out the dates and every member is made again.
* `make --log` writes all output to `make.log` too, with the commands that are
  silent and the result (`--log=FILE` names another file): handy to search
  a long build afterwards. `--log=FILE.html` also makes a page for people from it:
  errors, times and the log.
* On a terminal, or with `QMAKE_KEEP_GOING=1`, make doesn't stop at a file that
  fails: it goes on with the files that don't need it, and only with files. In your
  pipes it stops at the first error, as GNU make does; `-k` goes on with everything.
* Output in pipes and logs is plain. make's `[n/total]` and the line that
  shows where a quiet `./configure` is appear only on a terminal;
  `QMAKE_PROGRESS=0` or `1` overrides the first.
* A failed recipe with a missing tool prints a hint naming installed
  alternatives. `QMAKE_HINTS=0` keeps the output to exactly what GNU make
  prints.
* `QMAKE_ISOLATE=1` runs recipes in qpsh worker processes (one per job,
  reused), so a crash fails only that recipe (`Error 139`) and the other
  jobs finish. Builds take 1-3% longer (x264, curl's CMake makefiles,
  FFmpeg); it is off by default.
* CMake works with `-G "Unix Makefiles"`, which uses qpsh's make, or with
  `-G Ninja`. Running `cmake`, `meson` or `ninja` loads the environment of
  the compiler in `CC`: MSVC's, Intel's, or none for gcc. With neither `CC`
  nor `CXX` set, a new build folder is for the gcc on `PATH`, as without qpsh, or
  for `cl` when there is no gcc or the project has libraries from organic, which
  are for MSVC. To be sure, set `CC` and `CXX`.
  `cargo` and `rustc` get MSVC's too in a folder with organic libraries.
* Autotools-style `./configure` scripts run in qpsh. `uname -s` reports
  `MINGW64_NT-…` (as Git Bash does), and the build triple is
  `x86_64-w64-mingw32`, as in MSYS2. qpsh sets it through `CONFIG_SITE`,
  unless you have a `CONFIG_SITE` of your own. curl, OpenSSL, SQLite and a dozen
  others are built this way after every change to qpsh: `tests/projects/build.sh` in
  the repository shows each one's commands. Larger: `examples/build-ffmpeg.sh`
  and `examples/build-linux.sh`, a Linux kernel.

## Differences from bash on Linux

* There is no `fork`. Subshells are copies inside the same process; as in
  bash, `$$` stays the same in them and `$BASHPID` changes. `&`, `wait`,
  `jobs` and `kill` work normally (also `kill $$` from a watchdog
  subshell); a killed job ends with status 143.
* File names may contain `:` and `*?"<>|` (stored as private-use
  characters, as Cygwin/MSYS2 do); native programs see those characters.
* One process also means one crash could end everything, so qpsh contains
  what it can: runaway recursion (a script sourcing itself, `eval` loops)
  stops with `maximum nesting level exceeded`, functions stop at
  `FUNCNEST` (default 4000), and an internal error in a pipeline stage,
  background job, make recipe or interactive command fails only that
  command (status 70). A real crash (an access violation) ends the qpsh
  process with a message saying so; for make, `QMAKE_ISOLATE=1` contains
  even that (see above).
* File modes: a file without a stored mode is shown as directories 755,
  files 644, read-only files without w, and `.exe`/`.bat`/`#!` scripts
  with x. `chmod` stores a mode the way WSL does (the extended attribute
  `$LXMOD`), only when it differs from that, and sets the Windows
  read-only attribute from the owner's w bit. `ls -l`, `stat`, `test`,
  `find -perm`, `cp`, `install`, `mkdir -m` and `tar` use stored modes,
  and a file whose stored mode has no x bit can't be run (`Permission
  denied`), as on Unix. Volumes without extended attributes (FAT, exFAT)
  keep only the read-only attribute. Owners (`chown`) are not stored.
  `test -x foo` also accepts `foo.exe`.
* Symlinks are rare on Windows; packages and tools don't rely on them.
* Windows limits command lines to 32 KB. Longer ones for compilers, linkers
  and `ar` go through a response file automatically; other programs fail
  with `Argument list too long` (status 126), so use `xargs`.

## When something goes wrong

| symptom | check |
|---|---|
| `command not found` | `type NAME`; is it installed and on `PATH`? |
| headers or libraries not found | `organic` (is the prefix active?), `pkg-config --debug NAME`, `organic which NAME` |
| `DLL not found: x.dll` | the program was built with a library whose folder isn't on `PATH`: run it inside the project (`organic` shows its folders), or copy the DLL next to it |
| `DLL of another version: DIR/x.dll has no ...` | another program's `x.dll` comes first on `PATH`, often another gcc's `libstdc++-6.dll`: put the right folder before `DIR` |
| the wrong compiler environment | `echo "$VCToolsInstallDir"`; `vsenv -r` reloads it |
| a make rule does the wrong thing | `make -n` (dry run), `make -p` (database) |
| need the program on `PATH` instead of a built-in | set `QPSH_NATIVE="find sort"` (in the script, or in the environment before starting qpsh) |
