# Build FFmpeg on Windows with qpsh alone: organic gets the libraries and
# nasm from conda-forge, the compiler is MSVC or clang, make and pkg-config
# are qpsh's own. No MSYS2, no setup.
#
#   qpsh examples/build-ffmpeg.sh msvc  [WORKDIR]
#   qpsh examples/build-ffmpeg.sh clang [WORKDIR]
#
# WORKDIR defaults to $TMPDIR/ffmpeg-build. FFmpeg is cloned there (once)
# and installed to WORKDIR/install-<toolchain>.
set -e
TC=${1:-msvc}
W=${2:-${TMPDIR:-/tmp}/ffmpeg-build}
case $TC in
  msvc) CFG="--toolchain=msvc" ;;
  clang) CFG="--toolchain=msvc --cc=clang-cl --cxx=clang-cl --ld=lld-link" ;;
  *) echo "usage: build-ffmpeg.sh msvc|clang [WORKDIR]" >&2; exit 2 ;;
esac
step() { printf '\n=== %s  (%s)\n' "$1" "$(date +%H:%M:%S)"; }

mkdir -p "$W"
cd "$W"
[ -d src ] || git clone --depth 1 --branch n9.1 https://git.ffmpeg.org/ffmpeg.git src
cd src

step "libraries"
organic add nasm zlib dav1d libopus lame x264 libwebp

step "configure ($TC)"
mkdir -p "build-$TC" && cd "build-$TC"
../configure $CFG --prefix="$W/install-$TC" --disable-doc \
  --enable-gpl --enable-libx264 --enable-libdav1d --enable-libopus \
  --enable-libmp3lame --enable-libwebp --enable-zlib

step "make"
make -j
make install

step "test"
B="$W/install-$TC/bin"
"$B/ffmpeg.exe" -hide_banner -version | head -2
"$B/ffmpeg.exe" -hide_banner -loglevel error -y \
  -f lavfi -i testsrc2=duration=2:size=320x240:rate=25 -f lavfi -i sine=duration=2 \
  -c:v libx264 -preset veryfast -c:a libmp3lame "$W/test-$TC.mp4"
"$B/ffprobe.exe" -hide_banner -loglevel error -show_entries stream=codec_name,duration -of compact "$W/test-$TC.mp4"
step "done: $B"
