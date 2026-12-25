# Changes

`qpsh --version` prints the version and the commit it was built from.

## 0.2.0 (2026-12-25)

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

* `doas`, the terminal's title, folder and prompt marks, the clipboard as
  `/dev/clipboard`.
* make: archive members, `QMAKE_ISOLATE`; GNU make's behaviour in the details real
  projects depend on.
* patch, m4, tar, xz, zstd and bzip2 built in; perl on first use.
* Libraries for gcc, llvm-mingw and zig; Fortran, CUDA and Intel's compilers.
* A project's libraries are used only if organic made them on this PC, or after
  `organic allow`.
* bash's behaviour in many more places, and every command timed against MSYS2's.
