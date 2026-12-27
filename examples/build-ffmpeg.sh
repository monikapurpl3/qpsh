# Build FFmpeg on Windows with qpsh alone: organic gets nasm, the libraries
# and, if asked, gcc; make and pkg-config are qpsh's own. No MSYS2, no setup.
#
#   qpsh examples/build-ffmpeg.sh msvc|clang|gcc [WORKDIR]
#
# msvc and clang (clang-cl) need Visual Studio or its Build Tools; gcc comes
# from conda-forge.
#
# NONFREE=1 adds fdk-aac, which vcpkg builds from source with that compiler,
# and OpenSSL. FFmpeg's licence then doesn't allow giving the result to
# anyone else.
#
# WORKDIR defaults to $TMPDIR/ffmpeg-build. FFmpeg is cloned to WORKDIR/src
# (once), built in WORKDIR/build-<compiler> and installed to
# WORKDIR/install-<compiler>.
set -e
TC=${1:-msvc}
W=${2:-${TMPDIR:-/tmp}/ffmpeg-build}
libs="nasm zlib bzip2 lzma dav1d aom svt-av1 x264 x265 openh264 libwebp opus lame vorbis freetype harfbuzz fontconfig zimg sdl2"
enable="--enable-gpl --enable-version3 --enable-libdav1d --enable-libaom --enable-libsvtav1 --enable-libx264 --enable-libx265
  --enable-libopenh264 --enable-libwebp --enable-libopus --enable-libmp3lame --enable-libvorbis --enable-libfreetype
  --enable-libharfbuzz --enable-libfontconfig --enable-libzimg --enable-sdl2"
case $TC in
  msvc) CFG="--toolchain=msvc" ;;
  clang) CFG="--toolchain=msvc --cc=clang-cl --cxx=clang-cl --ld=lld-link" ;;
  gcc) CFG="" libs="gcc gxx $libs" ;;
  *) echo "usage: build-ffmpeg.sh msvc|clang|gcc [WORKDIR]" >&2; exit 2 ;;
esac
if [ -n "$NONFREE" ]; then
  libs="$libs fdk-aac openssl"
  enable="$enable --enable-nonfree --enable-libfdk-aac --enable-openssl"
fi
step() { printf '\n=== %s  (%s)\n' "$1" "$(date +%H:%M:%S)"; }

mkdir -p "$W/build-$TC"
cd "$W"
[ -d src ] || git clone --depth 1 --branch n9.1 https://git.ffmpeg.org/ffmpeg.git src
cd "build-$TC"
# The libraries go here, also when WORKDIR is inside another project.
[ -f organic.toml ] || echo "[dependencies]" > organic.toml

step "libraries"
# (--yes: build those that nobody has ready-made without asking.)
organic add --yes $libs

step "configure ($TC)"
../src/configure $CFG --prefix="$W/install-$TC" --disable-doc $enable

step "make"
make -j
make install

step "test"
B="$W/install-$TC/bin"
"$B/ffmpeg.exe" -hide_banner -version | head -2
"$B/ffmpeg.exe" -hide_banner -loglevel error -y \
  -f lavfi -i testsrc2=duration=2:size=320x240:rate=25 -f lavfi -i sine=duration=2 \
  -c:v libx265 -preset veryfast -c:a libmp3lame "$W/test-$TC.mp4"
"$B/ffprobe.exe" -hide_banner -loglevel error -show_entries stream=codec_name,duration -of compact "$W/test-$TC.mp4"
step "done: $B"
