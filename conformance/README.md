# Conformance

How closely qpsh follows the originals. Its `make` passes GNU make's own test suite as far as
GNU make 4.4.1 does on Windows: 1,379 of 1,392 checks (`make.sh`, 2026-12-27). The five of its files
with failures are the same for both.

The shell follows bash, measured five ways: the Oils
project's spec tests, bash's own test suite, random scripts, bats-core's test
suite (a large real bash program), and release configure scripts. The scripts
here run the suites. The first two were measured on 2027-01-02 with the version after 0.2.2, random scripts
on 2026-12-26, the others on 2026-12-21, all against bash 5.2.

| suite | measure | bash 5.2 | qpsh |
|---|---|---|---|
| [Oils spec tests](https://github.com/oils-for-unix/oils/tree/master/spec) (2,429 cases in 122 files) | same stdout and exit status as bash | — | 93.8% |
| bash 5.2 `tests/run-*` (83 scripts) | lines of the `.right` files produced | 98.7% (65 scripts pass) | 97.8% (44 scripts pass) |
| random scripts, `bench/fuzz.py shell` (8,000 of them) | same output and status as bash | — | 99.7% |
| [bats-core](https://github.com/bats-core/bats-core) 1.14.0 `test/*.bats` (482 tests) | tests passing | 469 | 468 |
| 6 release configure scripts, MinGW gcc | same `config.h` as under MSYS2 bash | — | all 6, 4–8× faster |

For scale: bash itself matches what the Oils spec files expect of bash in
95.1% of the cases, so the spec files aren't an exact description of bash.
The comparison here is with what bash 5.2.26 actually printed, recorded on Linux by the same script.

Other shells on Windows, measured the same way on the same day:

| | qpsh | MSYS2's bash 5.3.20 | unabashed 0.10.1 (w64devkit's shell) |
|---|---:|---:|---:|
| Oils: same as bash on Linux | 93.8% | 95.8% | 92.0% |
| bash's tests: lines as expected | 97.8% | 94.6% | 97.1% |

Numbers from before 2027-01-02 aren't comparable. The runner gave the cases the path of the shell in `$SH`, where
many ask for its name (`case $SH in bash)`); interactive ones read the settings of the account; and what one shell left in a
folder was there for the next. For bash's tests, a script that crashed or had no `diff` counted as passed.

bats was run per file with a 180 s limit, with one local change to a
scratch copy: its absolute-path checks also accept `C:/` (`[[ $p == /* ]]`
in five places). The remaining failures are those path checks in other
forms, and one test that says it doesn't support Windows. Ctrl-C has tests
of its own: `cargo test -p qpsh --test interrupt` sends real Ctrl-C events
to its scripts and compares with what bash did on SIGINT.

### Configure scripts

`CC=gcc ./configure --disable-nls`, the same MinGW gcc, MSYS2 bash 5.2 in
a MINGW64 environment vs qpsh:

| project | MSYS2 bash | qpsh | config header |
|---|---|---|---|
| expat 2.7.1 | 78.0 s | 9.7 s | identical (43 entries) |
| m4 1.4.19 | 283.5 s | 72.8 s | identical but `SYSCMD_SHELL` (`/bin/sh` in MSYS2, `cmd` natively) |
| make 4.4.1 | 109.6 s | 17.4 s | identical but `PATH_SEPARATOR_CHAR` (`:` in MSYS2, `;` natively) |
| pcre2 10.45 | 64.2 s | 9.5 s | identical (109 entries) |
| sed 4.9 | 246.4 s | 58.3 s | identical (640 entries) |
| xz 5.8.1 | 144.4 s | 17.2 s | identical (183 entries) |

Both set the build triple to `x86_64-w64-mingw32` through a `config.site`
(`config.guess` alone says `x86_64-pc-mingw64`). make was measured again on
2026-12-23.

## What still differs

Of the Oils cases that differ from bash (332; counted when there were 322):

* 101 are interactive features: prompt escapes, completion, `fc`, history,
  `bind`, startup files.
* 28 are `cd` and `dirs` showing `C:/...` where bash has `/tmp/...`.
* 16 are `type` and `command -v`: where a command is, or that it is built in.
* 11 are for Oils' own shell (YSH) only.
* The rest come one to nine from a file. Many are Windows: no `ulimit`, fifos
  or setuid bits, no `/etc/passwd`, no byte strings (`$'\377'`, lengths with
  `LC_ALL=C`).

Of bash's own test suite, what is missing is mostly in a few scripts:

| script | lines that differ | why |
|---|---|---|
| `intl` | 906 | locales such as `zh_HK.big5hkscs`, and strings that are no UTF-8 |
| `history`, `histexpand` | 530 | `set -o history` in scripts |
| `globstar` | 240 | `**/a/**`: some folders are there twice, once with a `/` at the end (bash lists some names several times) |
| `dbg-support` | 240 | `shopt -s extdebug`, `BASH_ARGV` |
| `builtins`, `dirstack`, `type` | 350 | paths such as `/usr`, `/bin/sh` |
| `complete`, `jobs`, `shopt` | 170 | interactive features and job control |

Of the random scripts, those that still differ are on purpose or about Windows:
`\` separates folders in `*/\\`, no file is without permission to run, qpsh goes
on after some errors where bash's `set -e` ends with status 0, and
`[[ a =~ { ]]` says that the pattern is wrong.

## Speed

Conformance work must not cost speed. Each change was timed against the
build before this work started (commit `ecfd618`), alternating the two
builds, best of three or more runs:

* Shell micro-benchmarks (`bench2.sh`): loops, arithmetic, assignments,
  function calls, `[[ ]]`, `case` and redirections are 7–32% faster;
  `${#a[@]}` on a large array no longer copies it (800 ms to under 1 ms).
  Listing the keys of a large associative array (`${!a[@]}`) is about
  10% slower: it now gives them in bash's order.
* Arrays: reading `${a[i]}` from a 10,000-element array copied the whole
  array each time (3.6 s for 10,000 reads); it now takes 13 ms.
* File operations (`bench3.sh`), best of three, with MSYS2's bash for
  comparison:

  | | MSYS2 bash | before | now |
  |---|---|---|---|
  | 20,000 `echo x > file` | 3105 ms | 1942 ms | 1995 ms |
  | 50,000 `[ -f file ]` | 2978 ms | 1846 ms | 429 ms |
  | 20,000 `cd dir; cd ../..` | 23249 ms | 55380 ms | 3310 ms |
  | 20 globs of 3,582 DLLs under `/c/...` | 185 ms | no match | 115 ms |

  `cd` was slower than MSYS2's: VTune showed 93% of it in organic's
  prefix detection, a dozen path lookups per parent directory. Directory
  markers are now cached against each directory's write time, so they stay
  exact. `[` (not `test`) read the current directory on every call
  because a lone `[` was taken for a glob pattern.
* Configure scripts (`bench_cfg.py`, same MinGW gcc): xz 13.8 s vs
  13.5 s, pcre2 8.1 vs 8.1, make 17.1 vs 17.3, expat 8.4 vs 8.2; parsing
  them alone (`qpsh -n`) is within 3 ms of before.

```sh
qpsh conformance/bench2.sh                      # per-segment times
python -I conformance/benchcmp.py LOG base main # best-of comparison of logged runs
```

## Running the suites

The harness is Python 3 (standard library only). Run anything it reads
from a download with `python -I`.

### Random scripts

`python -I bench/fuzz.py shell --ref ssh:USER@HOST` writes scripts that work on a
few variables, arrays and files, and runs each in bash there and in qpsh here.
`--show` prints the ones that differ. The same seed gives the same script.

### Oils spec tests

1. Get the Oils repository (the results above used commit
   `d114978ca467143f171a835cbcbe8ab6ccc009a7`), without line-ending
   conversion:

   ```sh
   git clone -c core.autocrlf=false https://github.com/oils-for-unix/oils.git
   ```

2. Record bash's output on Linux with bash 5.2. The spec helpers in
   `spec/bin` start with `#!/usr/bin/env python2`; `shim/python2` runs
   them with Python 3:

   ```sh
   SPEC_PATH=oils/spec/bin:conformance/shim:/usr/bin:/bin \
     python3 conformance/spec_run.py --shell bash --oils oils --tmp /tmp/spec --out bash.json
   ```

3. Run qpsh on Windows the same way (`SPEC_PATH` is a Windows `PATH`:
   `oils\spec\bin;conformance\shim;<qpsh folder>;C:\Windows\System32;C:\Windows`):

   ```sh
   python -I conformance/spec_run.py --shell C:/path/to/qpsh.exe --oils oils --tmp C:/tmp/spec --out qpsh.json
   ```

4. Compare, and look at the cases that differ:

   ```sh
   python -I conformance/spec_compare.py oils bash.json qpsh.json --fails fails.json
   python -I conformance/show.py fails.json
   ```

### bash's own tests

1. Get [bash-5.2.tar.gz](https://ftp.gnu.org/gnu/bash/bash-5.2.tar.gz)
   (SHA-256 `a139c166df7ff4471c5e0733051642ee5556c1cc8a4a78f145583c5c81ab32fb`)
   and extract it.
2. Build the three test helpers with MSVC; `stub/` stands in for the
   configured headers and makes their output binary (LF):

   ```sh
   cd bash-5.2
   for h in recho zecho printenv; do
     cl /nologo /O2 /I../conformance/stub support/$h.c ../conformance/stub/binstdout.c /Fe:tests/$h.exe
   done
   ```

3. Copy `qpsh.exe` to a file named `bash.exe` (qpsh behaves as bash
   under that name) and run:

   ```sh
   python -I conformance/bashtests.py --shell C:/path/to/bash.exe --tests bash-5.2/tests --tmp C:/tmp/bt --out qpsh.json
   python -I conformance/bt_score.py bash-5.2/tests qpsh qpsh.json
   ```

   Record `bash.json` the same way with bash on Linux (helpers built with
   gcc) to compare.

4. To work on the differences, `scripts.py` runs each of the 471 scripts in there on its own. Once with
   bash on Linux, then as often as needed (half a minute) with qpsh:

   ```sh
   python3 conformance/scripts.py record /usr/bin/bash /path/to/bash-5.2/tests ref       # on Linux
   python -I conformance/scripts.py record C:/path/to/bash.exe C:/path/to/bash-5.2/tests got
   python -I conformance/scripts.py compare ref got            # which ones, by the number of lines
   python -I conformance/scripts.py compare ref got -v nameref15
   ```

### bats-core

bats-core 1.14.0 from its GitHub release archive
(`v1.14.0.tar.gz`, SHA-256
`bb537b70b15b732f6d8827dd6578e3d8ce166636ce1f18ea9a074184fcce9177`).
In a scratch copy, make its absolute-path checks accept drive paths (add
`|| $p == [A-Za-z]:/*` to the `== /*` tests in
`lib/bats-core/test_functions.bash`, `lib/bats-core/common.bash` and
`libexec/bats-core/bats`), then:

```sh
python -I conformance/batsfiles.py --shell C:/path/to/qpsh.exe --bats bats-core-1.14.0 --bin C:/path/to/qpsh-bin --out bats-out
```

### Configure scripts

`corpus.py` extracts each tarball twice, runs `CC=gcc ./configure
--disable-nls` under qpsh and under MSYS2's bash, and compares the
generated headers:

```sh
python -I conformance/corpus.py --qpsh C:/path/to/qpsh.exe --msys C:/msys64 --dl DOWNLOADS --work WORKDIR --out corpus.json
```

The tarballs, from the projects' official release pages:

| file | SHA-256 |
|---|---|
| expat-2.7.1.tar.gz | `0cce2e6e69b327fc607b8ff264f4b66bdf71ead55a87ffd5f3143f535f15cfa2` |
| m4-1.4.19.tar.xz | `63aede5c6d33b6d9b13511cd0be2cac046f2e70fd0a07aa9573a04a82783af96` |
| make-4.4.1.tar.gz | `dd16fb1d67bfab79a72f5e8390735c49e3e8e70b4945a15ab1f81ddb78658fb3` |
| pcre2-10.45.tar.gz | `0e138387df7835d7403b8351e2226c1377da804e0737db0e071b48f07c9d12ee` |
| sed-4.9.tar.xz | `6e226b732e1cd739464ad6862bd1a1aba42d7982922da7a53519631d24975181` |
| xz-5.8.1.tar.gz | `507825b599356c10dca1cd720c9d0d0c9d5400b9de300af00e4d1ea150795543` |
