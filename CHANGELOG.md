# Changes

`qpsh --version` prints the version and the commit it was built from.

## After 0.3.0

* `examples/build-linux.sh` builds a tiny Linux kernel (7.3.11) with LLVM, as its source comes,
  and starts it in QEMU.

## 0.3.0 (2027-01-02)

The shell follows bash much more closely, organic uses the libraries that are on the PC already and writes reports (SBOMs, licences), and
make keeps a log.

* organic's own folder is `%USERPROFILE%\.qpsh\organic` now, no longer `%LOCALAPPDATA%\organic`. Apps
  from a package, such as an AI agent's, have a copy of their own of a folder there: what an agent
  installed with `organic add -g`, or a project you allowed, wasn't known in your terminal, and
  the other way round. What is in the old place moves along by itself, both copies if there are two.

**organic uses what is there**

* Libraries that are installed on the PC already are used as they are: Qt, Boost, Intel's oneAPI, an SDK, anything
  that has CMake or pkg-config files. organic has no list of them. It looks where environment variables and
  installed programs point to, in Program Files and in the folders at the top of the system drive. If the project's
  build files ask for a newer version, it says so and gets that one. With `--conda`, or `ORGANIC_INSTALLED=0` in the
  environment, they come from conda-forge.
* Less is built on your PC. What ConanCenter has ready-made comes before what vcpkg would build. If vcpkg would
  also build libraries that conda-forge has ready-made, only the missing library is built, from its own source.
* In a project that comes with a `vcpkg.json`, `organic add` leaves that file as it is and makes an `organic.toml`.
  Before, vcpkg built all of the project's libraries. It still does if it was used there before, or with `--vcpkg`.
* `organic add 'portaudio[asio]'` asks vcpkg for a library with an optional part, as vcpkg writes it.
* `organic scan` reads `vcpkg.json` and versions such as `find_package(Boost 1.76)`, and leaves out copies of vcpkg,
  programs, and parts of Windows that a project looks for.
* A library that is newer than Visual Studio's copy of vcpkg is found, and one that Conan says needs a newer C++ is built with it.
* A package that conda-forge goes on with under another name (`vulkan-headers`, last built in 2023, is
  `libvulkan-headers` now) is taken under that one.
* gcc works when Meson or another program starts it and a library brought MinGW DLLs with the names of gcc's own.
* A library ready-made by ConanCenter is a DLL where there is one: that goes with every C runtime.
* Meson, CMake and ninja find a `pkg-config` also when `qpsh.exe` isn't installed but only a file somewhere.
* So they do next to Strawberry Perl, whose `pkg-config.bat` Meson refuses.
* `organic tree` shows what each of the project's packages needs. `organic report` writes it to a file with sources, checksums and
  licences: as a page with a drawing, as an SBOM (CycloneDX or SPDX), as JSON, or as a graph for Graphviz or Mermaid.
  Licences of libraries that organic builds itself are noted when it builds them.
* `pkg-config` writes the path of a library with `/`: CMake stopped at the `\U` of `C:\Users`.
* If a library is written for Unix and there is no gcc on the PC, organic names the command that gets one and builds it
  with that: `CC=gcc organic add` used clang again. And the log stays when only a part of a library could be built.

* [40 projects](https://github.com/monikapurpl3/qpsh/wiki/Projects) are built after every change, ten more than before: cairo,
  harfbuzz, libarchive, libgit2, libsndfile, and five programs with many libraries: KeePassXC, mpv, OpenTTD,
  qBittorrent and Tenacity, the last with Steinberg's ASIO.

**Commands**

* When time is up, `timeout` ends everything that its command has started, as GNU's does: programs in the background
  and those whose parent is gone went on before. `timeout -s INT` no longer ends the script that it is in.
* `ps` takes options written together: `ps -eo pid,args`, `ps axo comm`.

**Programs that can't start**

* A program that lacks a DLL, or crashes, shows no window any more that somebody has to click away: in a script, or on
  a build server, it waited forever. qpsh says which DLL is missing, as before. MSYS2's shell does the same.

**When linking fails**

* If a library is for another C runtime than the program (`cl -MD` and `-MT`), or made with gcc for a program that isn't,
  qpsh says which one after the linker's errors, and the `organic` command that gets one that fits. That works for
  what qpsh starts and for `ninja`, `cmake --build`, `nmake` and other makes. `QMAKE_HINTS=0` turns it off.

**make**

* `make --log` writes all that is shown to `make.log` as well (`--log=FILE` to another file), and also the commands
  that don't show (`@`, `-s`), those of makes inside it, and how it ended.
* `make --log=build.html` makes a page from the log when everything is over: errors, warnings, when each recipe ran, which took
  longest, and the log itself.
* When a file can't be made, make on a terminal goes on with the files that don't need it, and the next `make` does the
  rest. Only files: after a failed `test`, nothing is installed or uploaded. `make -S` stops at the first error, as make still does in
  scripts and pipes. `make -k` is as it was.
* Qt's own `qmake` finds Microsoft's compiler without a developer prompt.
* A variable that comes from the environment and is changed in the makefile has the new value in recipes as well. They had
  the old one. What the makefile leaves alone goes on as it is: a `$` in it was taken for a variable before.
* What Linux' makefiles need, as in GNU make: a pattern rule may name prerequisites that only stand in `.PHONY`, and an
  exported variable may use `$(shell)`, which gets the variable itself.
* `$(subst :, ,LIST)` takes `C:/a:D:/b` apart into two folders, not four words.
* Dependency files that gcc and clang write (`-MMD`) have `/` in paths and Unix' line ends, for projects with programs or sed
  scripts that read them, such as Linux, U-Boot and BusyBox.

**At the prompt**

* A `!` in a heredoc is only a `!`, as in bash. `cat <<'PY'` with a Python script in it ended with
  `event not found`, and the file it was for wasn't written. Nor is history looked for in comments, `${!name}`,
  `$!x` and `[!a-z]`.
* Paths without quotes as they are written elsewhere on Windows work at the prompt when their folder exists:
  `cd C:\Users\me`, `.\configure`. So do `$env:NAME` and `$env:NAME = "x"`. Commands of PowerShell are still
  not there, but the message says what they are called here. In scripts all of this is as in bash.
* A second Ctrl-C ends MSBuild at once, which otherwise waits up to 5 seconds for its compilers.
* `findstr`, `more`, `fc` and the other tools in Windows' System32 get `/tmp/x` and `/c/x` with backslashes: they took the
  slashes for options. `wsl` gets such paths as they are.

**The shell, closer to bash**

* `! time x`, `a | time cat` and `a | ! cat` crashed qpsh, and every shell in its window with it. They run now, or are the errors that they are in bash.
* After a redirection that failed (`echo x >&7`), the next built-in tool, such as `cat`, reported an error although it had done
  its work. With `set -e` the script ended there.
* Bytes that aren't UTF-8 stay what they are in variables: `while read -r line` over an old Latin-1 file, `$(cat file)`, `mapfile`.
  A replacement character took their place before. `$'\xc3\xa9'` is an `é`, no longer two characters.
* New: history in scripts (`set -o history`, `history`, `fc`), the restricted shell (`set -r`, `qpsh -r`), `enable -n`, `set -k`, `set -P`
  and `set -t`, `declare -c`, `${x@P}`, `printf %n`, `[[:ascii:]]` and `[[.a.]-[.z.]]`. In prompts: `\D{format}`, `\l`, `\#` and `$PROMPT_DIRTRIM`.
* Errors, aliases, `set -e` in pipelines, POSIX mode, subscripts and quotes in arithmetic, `**`, and how functions are shown, are
  closer to bash. What bash's own tests expect comes out in 97.7% of the lines. It was 87.7% in 0.2.2.
* `compgen -W` could run what stood behind a `)` in its list. It no longer does.
* `local a=("${a[@]}" x)` starts from the array outside, instead of an empty one, and in
  `local a=(1 2) b=("${a[@]}")` the second sees the first.
* References (`declare -n`) follow bash's rules everywhere: chains, elements (`declare -n r='a[$i]'`), whole
  arrays (`'a[@]'`), references without a name yet, loops over them, and warnings about those that
  lead back to themselves.
* Associative arrays: in `m=($key value)` words stay whole, `*` is no longer all files, and `readonly -A m=(...)`
  makes one. A key such as `]` in `$k` works in `((m[$k]++))`, `[[ m[$k] -eq 1 ]]` and `${s:m[$k]}`, one with a
  `=` in `declare`. A subscript with a command in it may have blanks.
* `declare -g` changes the global variable when a function has its own of that name. `declare -I`,
  `shopt -s localvar_inherit`, `+l`, `+u` and `local` alone or with `-p` do something now, and `-i`, `-l` and `-u` count for
  the elements of arrays and for `${a[i]=x}`.
* A function can't hide a global read-only variable. `x=1 declare x` keeps to the function. After
  `unset x`, a function's own x is still its own. `local X` without a value doesn't hide an exported X from programs.
* A command in the background reads the pipe or file that was given to the commands around it: `echo x | { cat & wait; }`.
* `RANDOM=42` starts the same numbers as in bash, `SECONDS=0` the clock. `$BASH_SUBSHELL` is there. `declare -p` shows them.
* `folder/**` of a folder that doesn't exist matches nothing. It became `folder/`. `**/a/**` no longer makes up names.
* `< <(...)` takes a tenth of the time or less, and `wait` notices the end of a command at once instead of up to 2 ms later.
* Functions with `local` arrays take about half the time.
* `fg` refuses jobs that were started without job control, instead of waiting for them. `jobs` shows the whole
  command, and with `%1` only that job.
* An alias may end in a comment or be nothing else. `[ -p <(...) ]` is true. `exec` of a missing command leaves the script
  running with `shopt -s execfail`.
* With `shopt -s extdebug`, the `DEBUG` trap decides whether a command runs, and `BASH_ARGV` has the arguments. `IGNOREEOF` and
  `ulimit -n NUMBER` are kept.
* `declare` alone lists variables and functions, like `set`. `hash -p`, `-d` and `-t` work.
* `conformance/scripts.py` compares each script of bash's tests with what real bash prints.

## 0.2.2 (2026-12-27)

A faster start, and two fixes for builds.

Who has something older than
[0.2.1](https://github.com/monikapurpl3/qpsh/releases/tag/v0.2.1) should read its list too: it has the
security fixes, which are all in here.

* qpsh starts in a fifth less time (5.8 ms instead of 7.4): the DLLs for downloads, checksums and
  accounts are loaded when something needs them. Always from Windows' own folder, as before.
* curl's `configure` finds `ar` when gcc's folder is the last in `PATH`: it looks through
  `$PATH:/usr/bin`, with a `:` after a Windows list, which `IFS=";"` splits there now.
* With a gcc that has no libraries of its own (WinLibs, w64devkit), projects with libtool make DLLs
  that use a library from organic, such as libpng with zlib. They only became static libraries:
  libtool doesn't find conda-forge's `z.lib`, which has the name `libz.dll.a` as well now.
* `bench/kernel.py` shows with Windows Performance Recorder what Windows' kernel and Defender do for
  qpsh and MSYS2, which VTune doesn't.

## 0.2.1 (2026-12-27)

The first version to download. Security fixes, a make that does as well as GNU's in GNU's own tests,
colours while you type, a much faster shell, and builds with more compilers.

**Security**

Found by going through all that an attacker could reach. Earlier versions, which were only
to be had as source, have all of them: please update.

* An argument of a batch file (`npm`, `code` and many others are) could be run as a command:
  `tool.cmd "$x"` with `%CMDCMDLINE:~-1%&command` in `x`. `cmd` replaces `%...%` inside quotes too.
  Other languages had this as "BatBadBut".
* `qpsh.exe` loaded a `winhttp.dll` or `bcrypt.dll` that lay next to it, in a folder with
  downloads for example. System DLLs only come from Windows' own folder now.
* `organic sync` installed ready-made packages from any server that a project's
  `organic.toml` or `organic.lock` names, and their programs come before yours in `PATH`. It
  asks now when they aren't from conda-forge.
* Names in `organic.toml`, addresses in `organic.lock` and links in packages could lead out of
  organic's folders, and a crafted baseline could give vcpkg another source.
* Descriptions from package indexes could hold terminal sequences. They are shown as plain text.
* The pipes behind `<(...)` and `>(...)` could be read by other accounts on the PC.
* PowerShell scripts ran with `-ExecutionPolicy Bypass`. With `RemoteSigned`, one that was
  downloaded has to be signed.
* `configure`'s settings are not taken from a folder in `C:\ProgramData` that another account made
  (only for user names with a space, on drives without short names).
* Downloads end at 4 GB, and never go from `https://` to `http://`.
* `bench/asan.sh` builds qpsh with AddressSanitizer, its C libraries too: 13,750 random and
  damaged archives and thousands of random calls of the text tools found no memory error.

**Building with other compilers**

* FFmpeg's `./configure --toolchain=llvm` and `--cc=clang` work. They stopped with
  "assembly enabled is not supported on platforms without aligned memory
  allocations": clang for Windows links with Microsoft's linker, and configure's
  options are for GNU's. qpsh translates those (`-Wl,--nxcompat`,
  `--out-implib` and the like). FFmpeg builds with gcc, clang,
  `cl`, `clang-cl`, Intel's icx, llvm-mingw and zig.
* `--toolchain=msvc --cc=icx-cl`, where Microsoft's `link` has to find Intel's libraries.
* The same for libtool with clang, for `cl -c -o x.o x.c`, which make's built-in
  rules write, and for C++11 options where Microsoft's headers need C++14.
* `configure` scripts made by autoconf no longer decide that clang and `cl` have no
  C99 or C11.
* CMake and Meson use the gcc on `PATH`, w64devkit's for example, when no compiler is
  named and the project has no libraries for another one. With Visual Studio
  installed, qpsh made them use `cl`.
* `configure` uses qpsh's own `sed`, `grep`, `install`, `mkdir` and `pkg-config`, not
  those of Git or w64devkit that come earlier on `PATH`. With Git's, in
  `C:\Program Files`, builds stopped with "no acceptable ld found" or "Something went
  wrong bootstrapping makefile fragments". For scripts that look for a tool themselves,
  Git's Unix folders on `PATH` have their short names (`C:/PROGRA~1/Git/usr/bin`).
* On a PC with only LLVM or Visual Studio, `ar`, `nm`, `ranlib`, `ld`, `dlltool` and
  `windres` are LLVM's, also when it isn't on `PATH`, which its installer doesn't do. Only
  `clang` was found there: projects with libtool stopped with "no acceptable ld found",
  and curl, xz, libiconv and OpenSSL for want of `windres`.
* Programs of Git, MSYS2 and Cygwin can write to `>> file` ("Bad file descriptor").
* Meson with clang links with LLVM's linker. Some versions of clang start
  Microsoft's, which can't read the archives Meson makes.
* `jom`, an `nmake` with several jobs (`organic add jom`), gets Visual Studio's
  environment. `libtoolize` works when qpsh isn't installed.
* `which` finds what qpsh loads when it is needed (`cl`, `nmake`, `msbuild`).
* `bench/guard.py COMMAND` caps memory, processes and time of what it runs, for test suites.
* `tests/projects/build.sh` builds 30 projects from their release archives with
  gcc, clang and `cl`: curl, OpenSSL, SQLite, libvpx, libxml2, Lua, xz...

**Speed**

* Shell code runs 2 to 6 times faster: loops, arithmetic, `[ ]`, `${x##*/}`, `case`. Two thirds
  of the time went to Windows' memory allocator; small blocks come from one of qpsh's own now,
  in make and the tools as well. Expressions in a loop are read once, and simple words and
  patterns take shorter ways.
* `echo "$x" | command` needs no thread and no pipe, and other pipelines use their threads
  again. `echo "$x" | cat` takes 2 µs instead of 75.
* `wc`, `tr` and `base64` work on 32 bytes at a time.
* make keeps its threads for the next recipes, and doesn't run `@:`, as GNU's doesn't.

* qpsh is built for every processor with AVX2 (x86-64-v3), not only for the one it is
  built on, and is as fast. A copy works on other PCs now.

**Shell**

* The command line has colours while you type: commands that exist, commands that don't,
  keywords, strings, variables, comments. It takes no longer than without them: a key is on the
  screen after 0.16 ms, as before. `QPSH_HIGHLIGHT=0` or `NO_COLOR` turns it off, and
  `QPSH_HIGHLIGHT='command=1;32:string=33'` changes them.
* Pasted text appears 30 times faster: 2,000 characters in 4 ms instead of 108.
* `[ -p /dev/stdin ]` tells whether something is piped into the script.

**Make**

* make has more colour on a terminal: the program and the file it makes in each command, the `CC`
  of lines like `CC x.o`, errors, warnings, and the summary at the end. The text is what it was,
  and into a file or a pipe nothing changes. `NO_COLOR` or `QMAKE_COLOR=0` turns it off.
* make passes GNU make's own test suite as far as GNU make 4.4.1 does on Windows: 1,379 of 1,392 checks
  (`conformance/make.sh`). For that, lines are read by GNU's rules, from left to right: a rule, its
  colon and its recipe can come from a variable, `#`, `;` and `:` inside `$(...)` are text, and
  `ifeq (a, b )` counts the blank. Messages about mistakes are the same, too.
* `.SECONDEXPANSION` for pattern rules, such as `obj/%.o: %.c | $$(@D)/.dir`. Only explicit and
  static pattern rules had it.
* Options that a makefile gives itself: `MAKEFLAGS += -j8 --no-builtin-rules`. They were ignored.
* `-I DIR` for included makefiles, `-L`, short forms of options (`--no-print`), `.WAIT`,
  prerequisites such as `-lz`, `.EXTRA_PREREQS`, `private` variables, `.NOTINTERMEDIATE`, `.POSIX`,
  `$(.VARIABLES)` and `$(.DEFAULT_GOAL)`.
* `$(MAKEFLAGS)` begins with a space when there are no one-letter options, as in GNU make: with
  `--no-print-directory`, makefiles that look for `n` in it took that for a dry run.
* A pattern rule for a folder (`obj/%.o`) goes before a general one (`%.o`).
* "Entering directory" comes with the first output, so `make -C dir` that says nothing else
  doesn't say it.

**Tools**

* `sed`, `grep` and `awk` take CR LF for a line end, as in MSYS2, so `$` matches at the end of what
  Windows programs write. A pattern that looks for `\r` still finds one; `sed -b`, `grep -U` and awk's
  `BINMODE=3` leave the text as it is, and `sed -i` keeps the line ends a file has.
* `dd`, compared with GNU's on about 110 cases.
* `getopt`, with which many scripts take their options apart. 4,000 random calls give the
  same as util-linux's.
* `zstd -d` ended with "premature end" and status 1, after writing everything, when the
  size was a multiple of 256 KB.
* `/dev/urandom` and `$SRANDOM` come from Windows' generator for keys. They came from a
  simple one that started from the time: don't use keys or passwords made with
  `/dev/urandom` in an earlier version of qpsh.
* `< /dev/zero` and `< /dev/urandom` don't end after 1 MB.

**organic**

* Before it builds a library on your PC, organic shows all of it at once, with where each
  comes from, what needs it, and "Did you mean ...?" for a likely typo, and asks. So it does for
  `organic sync` and `update`, for what vcpkg builds, and always for `scan --add`. Nothing is
  changed without a `y`. In a script it needs `--yes`.
* If a script needs `perl` and there is none, qpsh asks before it gets one from conda-forge, and
  without a terminal it only says how. It used to get it by itself, which
  `QPSH_AUTO_PERL=1` still does. `qpsh --install` no longer makes a `perl.exe` that stood in
  for one, and removes it: `configure` scripts believed that there is a perl.
* A library that is neither on conda-forge nor in vcpkg is looked for in more
  places: the project's own build files (CMake's FetchContent, Meson's wraps),
  ConanCenter, and its own source, which xmake's repository, Homebrew's index or
  Debian's name with a SHA-256. `organic add` also takes the address of a repository
  or a source archive. These go in the `[source]` section of `organic.toml`.
* That replaces the 24 recipes 0.2.0 had. An `organic.toml` that used one keeps
  working if you `organic remove` the library and add it again.
* `organic add autoconf automake libtool` builds GNU's own and makes `autoreconf`
  work.

**Fixed**

* libtool never ended when it linked a library with `-bindir`, as libffi does.
* A `configure` script that was the first to need Visual Studio's environment lost a variable while
  that was loaded, and could stop with hundreds of "command not found".
* `basename NAME -SUFFIX` took the suffix for options.
* The shell knows a keyword that a line goes on right after (`do\`, `then\`), as in libpng's makefile.
* Regular expressions with `^` in only one of several alternatives, such as
  `^b|z`, could match a `b` in the middle of a line: in `sed` addresses, awk's
  `~` and `[[ =~ ]]`. **This gave wrong output**, so check results of 0.2.0 and
  0.1.0 that depended on such a pattern.
* `tar x` made a folder instead of a file when the 100th byte of a long name
  was a `/`, and unpacked files with holes (`tar -S`) without the holes, both
  **without an error**. All four kinds of GNU's sparse files work now.
* `tar x` no longer hangs on a hard link to a folder, no longer follows `..` in the
  target of a hard link, skips the label of `tar -V`, says when a file replaces one
  whose name differs only in upper and lower case, and reads names in Latin-1.
  Links to names with `:` or `?` work, also with `ln -s`.
* `tail -f log | grep x`, and the same with `sed`, `cut`, `tr`, `uniq` and the other
  filters, show each line in a terminal when it comes, not when the input ends.
  `sed` looks ahead only for `$`, `n` and `N`, so `slow-command | sed 1q` ends at once.
* `timeout` and `kill` end a tool that waits for a silent pipe
  or writes to a full one. `timeout 60 make` stops make and removes half-made targets.
* `sed`, compared with GNU's on more than 30,000 random scripts: escapes, brackets with
  backslashes, `s///e`, `e`, `-s` and `-i` with several files, `-z`, a last line
  without a newline, ranges that end before they start, error messages.
* `grep` and `awk`, compared on 7,000 each: `grep` says `binary file matches`
  on stderr, `-o` works with `-A` and `-B`, `-T` and `-m0`; patterns that GNU's refuse are
  refused; awk prints `+inf` and `-nan`, reads only those as such, and `sub` on a missing
  field sets `NF`.
* `[[ $x =~ RE ]]` with an invalid RE has status 2.
* The shell, compared with bash on thousands of random scripts (`bench/fuzz.py shell`):
  * `while …; do echo x; done | head -1` ends. A built-in command that writes to a
    closed pipe gets SIGPIPE, as in bash.
  * Commands that are piped into `qpsh` run as they come, not once all are there, so a
    program can keep a shell open and talk to it. What such a command reads from
    standard input is the lines after it.
  * `$((x))` with `x=010` is 8, not 10; `i -= i--`, `cond ? a : b |= c`; the messages
    of arithmetic errors.
  * `[ -n x ]` with `shopt -s nullglob`; `*` and `@` in a variable as the key of an
    associative array; `IFS=: read -r a b <<< $*`; `read` keeps the `:` at the end of `y:z:`.
  * An error in an expansion ends the line as in bash, in `[[ ]]` and redirections too.
  * `coproc`, `wait $!` after `<(…)` and `>(…)`, `mapfile -C`, `TIMEFORMAT`, `time -p`,
    `&` in `${x/a/[&]}`, `[[=a=]]` and `[[.hyphen.]]`, `declare -n x=x` in a function,
    `BASH_COMMAND` without a trap, and `set -x` with bash's text.
  * `$$` doesn't repeat for scripts that one qpsh runs.
* Names that end in a blank or a dot work: `echo x > "a "` made `a`.
* `--install` works whatever the file is called (`qpsh-new.exe --install`).
* make: `$(1:$(p))` where `p` holds the `a=b`, and variables in `VPATH`.
* A program that reads a here-string or here-document leaves the rest for the
  next one.
* Background jobs of a script that ends go on, as in bash.
* `ld` and `as` no longer end silently when another program's DLLs come first
  on `PATH`.
* A Windows perl that `exec`s is waited for: OpenSSL's build depends on it.
* `sed` is up to four times faster: `s/fox/cat/` on 20 MB takes 22 ms instead of 90.
* awk's `gsub(/[aeiou]/, "")`, `sed 's/[0-9]//g'` and others that look for one character
  out of several are faster.
* `find -delete` removes links to folders; `mapfile` reads pipes ten times faster.

## 0.2.0 (2026-12-25)

All that came after the first version: archives, `patch`, `m4`, `doas` and other commands, gcc and more
compilers, bash's behaviour in many places, and progress for quiet builds.

**New**

* organic has recipes of its own for 24 libraries that neither conda-forge nor
  vcpkg has (xavs2, davs2, xvidcore, libplacebo, librist, zvbi, EVC and APV
  codecs...). `organic scan` and `organic search` show them.
* `organic add bison flex` gets the Windows build and installs it under those
  names.
* A quiet `./configure`, such as FFmpeg's, shows the line it is at, and the
  taskbar how far it is. `QPSH_PROGRESS=0` turns it off.
* make's `[n/total]` also appears for makefiles that hide their commands and
  print lines of their own, and in Windows Terminal's tab and the taskbar.
* `sort` uses temporary files when memory runs short, and `-S`, `-T` and
  `--batch-size` work. It is also faster: 0.8 instead of 1.1 seconds for 590 MB,
  2.3 instead of 5.1 with `-k3,3nr`.
* `sort`: `-f`, `-d` and `-i` count for `-V`, and `-f` for the units of `-h`; `-d`
  with `-i` keeps tabs; options that exclude each other are refused as in GNU's.
* When a program can't start because of a missing DLL, qpsh says which:
  `./ffmpeg: DLL not found: uavs3d.dll`. The same when a DLL of another version
  comes first on `PATH`.
* `qpsh.exe` has version information, and says so instead of crashing when it was
  built for a newer processor than the one it runs on.

**Since 0.1.0, before there was a list of changes**

* Commands: `tar`, `xz`, `zstd` and `bzip2`, `patch`, `m4`, `less`, `file`, `tree`, `iconv`, `watch`, `pgrep`,
  `pkill`, `killall`, `free`, `uptime`, `cal`, `clear`, `tput`, `cksum`, `dos2unix`, `whereis` and
  `doas`, which asks Windows for administrator rights. perl on first use.
* The shell: history with `!!` and `fc`, completion that scripts can program, `extglob`, `declare -n`,
  `getopts`, traps and Ctrl-C as in bash, and bash's behaviour and messages in many more places.
* The terminal: its title, folder and prompt marks, links, and the clipboard as `/dev/clipboard`.
* Text and paths: a console in UTF-8, tools that count characters and not bytes, paths over 260
  characters. `chmod` stores Unix modes the way WSL does.
* make: archive members (`lib.a(x.o)`), recipes in processes of their own (`QMAKE_ISOLATE`), makefiles from
  standard input, and GNU make's behaviour in the details real projects depend on.
* Compilers: libraries for gcc, llvm-mingw and zig, Fortran, CUDA and Intel's; CMake, Meson and Ninja
  get Visual Studio's environment as `cl` does.
* organic: `organic scan`, which reads a project's build files, and libraries from vcpkg in `organic.toml`.
  Packages without a SHA-256 are refused, and a project's libraries are used only if organic made
  them on this PC, or after `organic allow`.
* A crash in one tool no longer takes the whole shell along where that can be helped.
* Every command was timed against MSYS2's, and those that lost were made faster. `bench/pgo.sh` builds
  with a profile.

## 0.1.0 (2026-12-14)

The first version: a shell, make, the usual Unix tools and a library manager in one native program.

* A shell like `sh` and `bash`: arrays, `[[ ]]`, `local`, process substitution, a line editor with history
  search and completion. Pipelines, subshells and make's recipes run inside one process, since Windows has
  no `fork`.
* GNU make 4.4, checked against 75 recorded cases, with a job server for `-j`, `[n/total]` on a terminal, and
  a hint when a tool is missing.
* coreutils, `grep`, `sed`, `awk`, and `gzip` on all processor cores (from the 15th).
* The environments of Visual Studio and Intel's oneAPI, loaded when `cl`, `link` or `icx` is run.
* organic: `add`, `remove`, `sync`, `update` and `search` for libraries from conda-forge, vcpkg or pixi, a
  `pkg-config` that knows them, and projects whose libraries are there after `cd`.
* `examples/build-ffmpeg.sh` built FFmpeg 9.1 with Visual Studio's compiler and clang-cl.
* `qpsh --agent-guide`, the instructions for AI agents (from the 15th).
