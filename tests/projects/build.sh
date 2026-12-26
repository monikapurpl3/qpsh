#!/usr/bin/env qpsh
# Build third-party projects from their release archives, as their own
# instructions say, and run what came out.
#
#   qpsh tests/projects/build.sh [-w FOLDER] COMPILER [PROJECT...]
#
# COMPILER is gcc, clang (LLVM's, for MSVC's libraries) or cl. Each result is
# one line: project, build system, compiler, ok, FAILED or skipped (when the
# project isn't for that compiler), seconds. The log is in
# FOLDER/PROJECT-COMPILER.log. Nothing here works around qpsh: a project that
# needs a trick to build is a bug in qpsh.

work=$PWD/projects-work
[ "$1" = -w ] && { work=$2; shift 2; }
compiler=${1:?a compiler: gcc, clang or cl}
shift
jobs=${JOBS:-$(nproc)}
mkdir -p "$work" && cd "$work" || exit
work=$PWD   # (with / only: "D:\a/b" is a folder, but not for a makefile)

# name | version | build system | SHA-256 | address
list='
bzip2|1.0.8|make|ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269|https://sourceware.org/pub/bzip2/bzip2-1.0.8.tar.gz
curl|8.11.1|configure|c7ca7db48b0909743eaef34250da02c19bc61d4f1dcedd6603f109409536ab56|https://curl.se/download/curl-8.11.1.tar.xz
dav1d|1.6.0|meson|bf6e056c1260cd0de03bacc41a49c738809750c7c3544ec2629070dc512562b7|https://downloads.videolan.org/pub/videolan/dav1d/1.6.0/dav1d-1.6.0.tar.xz
jq|1.8.1|autoreconf|2be64e7129cecb11d5906290eba10af694fb9e3e7f9fc208a311dc33ca837eb0|https://github.com/jqlang/jq/releases/download/jq-1.8.1/jq-1.8.1.tar.gz
libjpeg-turbo|3.1.0|cmake|9564c72b1dfd1d6fe6274c5f95a8d989b59854575d4bbee44ade7bc17aa9bc93|https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/3.1.0/libjpeg-turbo-3.1.0.tar.gz
libiconv|1.18|configure|3b08f5f4f9b4eb82f151a7040bfd6fe6c6fb922efe4b1659c66ea933276965e8|https://ftpmirror.gnu.org/libiconv/libiconv-1.18.tar.gz
libvpx|1.15.0|own configure|e935eded7d81631a538bfae703fd1e293aad1c7fd3407ba00440c95105d2011e|https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.0.tar.gz
libxml2|2.13.5|configure|74fc163217a3964257d3be39af943e08861263c4231f9ef5b496b6f6d4c7b2b6|https://download.gnome.org/sources/libxml2/2.13/libxml2-2.13.5.tar.xz
lua|5.4.7|make|9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30|https://www.lua.org/ftp/lua-5.4.7.tar.gz
openssl|3.4.0|perl|e15dda82fe2fe8139dc2ac21a36d4ca01d5313c75f99f46c4e8a27709b7294bf|https://github.com/openssl/openssl/releases/download/openssl-3.4.0/openssl-3.4.0.tar.gz
opus|1.5.2|configure|65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1|https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz
pcre2|10.44|configure|d34f02e113cf7193a1ebf2770d3ac527088d485d4e047ed10e5d217c6ef5de96|https://github.com/PCRE2Project/pcre2/releases/download/pcre2-10.44/pcre2-10.44.tar.bz2
sqlite|3.47.2|configure|f1b2ee412c28d7472bc95ba996368d6f0cdcf00362affdadb27ed286c179540b|https://www.sqlite.org/2024/sqlite-autoconf-3470200.tar.gz
xz|5.8.5|configure|7393bd41ebac79c9817547f27b599a55db5574978f5902453f5a9e6665fec789|https://github.com/tukaani-project/xz/releases/download/v5.8.5/xz-5.8.5.tar.gz
zlib|1.3.1|cmake|9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23|https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz
'

# What a project needs besides a compiler comes from conda-forge.
need() { organic add "$@"; }

case $compiler in
    gcc) export CC=gcc CXX=g++ ;;
    clang) export CC=clang CXX=clang++ ;;
    cl) export CC=cl CXX=cl ;;
esac

cmake_build() {
    need cmake ninja && cmake -G Ninja -B b -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$inst" "$@" && ninja -C b && ninja -C b install
}
autotools_build() { ./configure --prefix="$inst" "$@" && make -j"$jobs" && make install; }

# Each runs in the project's source folder; `inst` is where it installs to.
# b_NAME_cl is for projects that have another way for Microsoft's compiler.
b_bzip2() { make -j"$jobs" CC="$CC" bzip2 && echo hello | ./bzip2 | ./bzip2 -d | grep hello; }
b_bzip2_cl() { nmake -f makefile.msc bzip2 && echo hello | ./bzip2 | ./bzip2 -d | grep hello; }
b_curl() { autotools_build --with-schannel --without-libpsl --disable-shared && t_curl; }
b_curl_cl() { cmake_build -DCURL_USE_SCHANNEL=ON -DCURL_USE_LIBPSL=OFF -DBUILD_SHARED_LIBS=OFF && t_curl; }
t_curl() { "$inst/bin/curl" -sSI https://curl.se | grep -i '^HTTP.* 200'; }
b_dav1d() { need uv ninja nasm && uvx meson setup b --prefix="$inst" --buildtype release && ninja -C b && ninja -C b install && "$inst/bin/dav1d" --version; }
b_jq() { need autoconf automake libtool && autoreconf -fi && autotools_build --with-oniguruma=builtin --disable-shared && echo '{"a":[1,2]}' | "$inst/bin/jq" '.a|add' | grep 3; }
b_jq_clang() { return 77; } # needs MinGW's unistd.h, pthread.h, libgen.h
b_jq_cl() { return 77; }
b_libiconv() { autotools_build --disable-nls && t_libiconv; }
b_libiconv_cl() { # INSTALL.windows
    local aux=$PWD/build-aux
    export CC="$aux/compile cl -nologo" CXX="$aux/compile cl -nologo" CFLAGS=-MD CXXFLAGS=-MD LD=link NM='dumpbin -symbols' STRIP=: AR="$aux/ar-lib lib" RANLIB=:
    autotools_build --host=x86_64-w64-mingw32 --disable-nls && t_libiconv
}
t_libiconv() { printf 'gr\374n' | "$inst/bin/iconv" -f latin1 -t utf-8 | grep 'grün'; }
b_libjpeg_turbo() { need nasm && cmake_build && "$inst/bin/djpeg" -bmp testimages/testorig.jpg >t.bmp && [ -s t.bmp ]; }
b_libvpx() { need perl nasm && ./configure --prefix="$inst" --target=x86_64-win64-gcc --disable-unit-tests --disable-docs && make -j"$jobs" && make install && "$inst/bin/vpxenc" --help | grep -i vp9; }
b_libvpx_clang() { return 77; } # its target for gcc is for MinGW
b_libvpx_cl() { # makes Visual Studio projects, without a compiler
    unset CC CXX
    need perl nasm && ./configure --prefix="$inst" --target=x86_64-win64-vs17 --disable-unit-tests --disable-docs && make -j"$jobs" && make install && find "$inst" x64 -name 'vpxenc.exe' | head -1 | { read -r e && "$e" --help | grep -i vp9; }
}
b_libxml2() { autotools_build --without-python --without-iconv --disable-shared && t_libxml2; }
b_libxml2_cl() { cmake_build -DLIBXML2_WITH_PYTHON=OFF -DLIBXML2_WITH_ICONV=OFF -DBUILD_SHARED_LIBS=OFF && t_libxml2; }
t_libxml2() { echo '<a><b/></a>' | "$inst/bin/xmllint" --format - | grep '<b/>'; }
b_lua() { make -j"$jobs" mingw CC="$CC -std=gnu99" && ./src/lua -e 'print(1+1)' | grep 2; } # its makefile links with a DLL, as only GNU ld can
b_lua_clang() { cd src && clang -O2 -o lua.exe $(ls ./*.c | grep -v luac.c) && ./lua -e 'print(1+1)' | grep 2; }
b_lua_cl() { cd src && cl -nologo -O2 -MD -Felua.exe $(ls ./*.c | grep -v luac.c) && ./lua -e 'print(1+1)' | grep 2; }
b_openssl() { need perl nasm && ./Configure mingw64 --prefix="$inst" no-tests no-docs && make -j"$jobs" && make install_sw && "$inst/bin/openssl" version; }
# (jom is nmake with several jobs: 2 minutes instead of 12 on 32 threads.)
b_openssl_cl() { need perl nasm jom && perl Configure VC-WIN64A --prefix="$inst" no-tests no-docs /FS && jom -j"$jobs" && jom -j"$jobs" install_sw && "$inst/bin/openssl" version; }
b_opus() { autotools_build --disable-shared --disable-doc && make -j"$jobs" check TESTS=tests/test_opus_padding.exe; }
b_opus_cl() { cmake_build -DOPUS_BUILD_TESTING=ON && ./b/test_opus_padding; }
b_pcre2() { autotools_build --enable-jit && t_pcre2; }
b_pcre2_cl() { cmake_build -DPCRE2_SUPPORT_JIT=ON && t_pcre2; }
t_pcre2() { echo hello | "$inst/bin/pcre2grep" 'h(.)l'; }
b_sqlite() { autotools_build --disable-shared && echo 'select 6*7;' | "$inst/bin/sqlite3" | grep 42; }
b_sqlite_cl() { nmake -f Makefile.msc sqlite3.exe && echo 'select 6*7;' | ./sqlite3 | grep 42; }
b_xz() { autotools_build --disable-nls && t_xz; }
b_xz_cl() { cmake_build && t_xz; } # windows/INSTALL-MSVC.txt
t_xz() { echo hello | "$inst/bin/xz" | "$inst/bin/xz" -d | grep hello; }
b_zlib() { cmake_build && ./b/example; }

failed=0
while IFS='|' read -r name version system sha url; do
    [ -n "$name" ] || continue
    [ $# = 0 ] || case " $* " in *" $name "*) ;; *) continue ;; esac
    archive=${url##*/} dir=$name-$compiler
    if [ ! -f "$archive" ]; then
        curl -fsSL -o "$archive.part" "$url" && mv "$archive.part" "$archive" || { echo "$name: no download"; failed=1; continue; }
    fi
    if [ "$(sha256sum <"$archive" | cut -d' ' -f1)" != "$sha" ]; then
        echo "$name: $archive has SHA-256 $(sha256sum <"$archive" | cut -d' ' -f1)"
        [ -n "$sha" ] && { failed=1; continue; }
    fi
    [ -d "$dir" ] && find "$dir" -delete
    mkdir -p "$dir/src" && tar -xf "$archive" -C "$dir/src" --strip-components=1 || exit
    start=$SECONDS
    build=b_${name//-/_}
    declare -F "${build}_$compiler" >/dev/null && build=${build}_$compiler
    (inst=$work/$dir/i; cd "$dir/src" && "$build") >"$dir.log" 2>&1 </dev/null
    case $? in
        0) result=ok ;;
        77) printf '%-14s %-8s %-14s %-6s skipped     -\n' "$name" "$version" "$system" "$compiler"; continue ;;
        *) result=FAILED failed=1 ;;
    esac
    printf '%-14s %-8s %-14s %-6s %-7s %4ss\n' "$name" "$version" "$system" "$compiler" "$result" $((SECONDS - start))
done <<<"$list"
exit $failed
