#!/usr/bin/env qpsh
# Build third-party projects from their release archives, as their own
# instructions say, and run what came out.
#
#   qpsh tests/projects/build.sh [-w FOLDER] COMPILER [PROJECT...]
#
# COMPILER is gcc, clang (LLVM's, for MSVC's libraries) or cl. `programs` are the
# big ones with many libraries, `others` the rest. Each result is
# one line: project, build system, compiler, ok, FAILED or skipped (when the
# project isn't for that compiler), seconds. The log is in
# FOLDER/PROJECT-COMPILER.log. Nothing here works around qpsh: a project that
# needs a trick to build is a bug in qpsh. After $LIMIT seconds (an hour) a project
# has failed, and its log says what was still running.

self=$(cd "$(dirname "$0")" && pwd)/${0##*/}
work=$PWD/projects-work build=
[ "$1" = -w ] && { work=$2; shift 2; }
[ "$1" = -1 ] && { dir=$2 build=$3; shift 3; } # (one of them, in a process of its own: see below)
compiler=${1:?a compiler: gcc, clang or cl}
shift
jobs=${JOBS:-$(nproc)}
mkdir -p "$work" && cd "$work" || exit
work=$PWD   # (with / only: "D:\a/b" is a folder, but not for a makefile)

# name | version | build system | SHA-256 | address
list='
bzip2|1.0.8|make|ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269|https://sourceware.org/pub/bzip2/bzip2-1.0.8.tar.gz
cairo|1.18.6|meson|1c767308174337a74694da0f3ec069c271452163a1ef4540964c50c301f157d4|https://cairographics.org/releases/cairo-1.18.6.tar.xz
curl|8.11.1|configure|c7ca7db48b0909743eaef34250da02c19bc61d4f1dcedd6603f109409536ab56|https://curl.se/download/curl-8.11.1.tar.xz
dav1d|1.6.0|meson|bf6e056c1260cd0de03bacc41a49c738809750c7c3544ec2629070dc512562b7|https://downloads.videolan.org/pub/videolan/dav1d/1.6.0/dav1d-1.6.0.tar.xz
fftw|3.3.11|configure|5630c24cdeb33b131612f7eb4b1a9934234754f9f388ff8617458d0be6f239a1|https://www.fftw.org/fftw-3.3.11.tar.gz
freetype|2.15.0|configure|93cd47eb719c325107f2d3cf087d06299e944c3b48a40b55537302304dea1dd5|https://download.savannah.gnu.org/releases/freetype/freetype-2.15.0.tar.xz
gmp|6.3.0|configure|a3c2b80201b89e68616f4ad30bc66aee4927c3ce50e33929ca819d5c43538898|https://ftp.gnu.org/gnu/gmp/gmp-6.3.0.tar.xz
harfbuzz|15.2.0|meson|e2ec49090744383cdbe7df808c1cedaafba06a97be8dc4211fe546ba585f12cb|https://github.com/harfbuzz/harfbuzz/releases/download/15.2.0/harfbuzz-15.2.0.tar.xz
jq|1.8.1|autoreconf|2be64e7129cecb11d5906290eba10af694fb9e3e7f9fc208a311dc33ca837eb0|https://github.com/jqlang/jq/releases/download/jq-1.8.1/jq-1.8.1.tar.gz
keepassxc|2.8.0|cmake|4ed4b77d375f021fc04648c257fedfb41dc13c6bd5c4965d8ded31284c9c653c|https://github.com/keepassxreboot/keepassxc/releases/download/2.8.0/keepassxc-2.8.0-src.tar.xz
libarchive|3.8.12|configure|eee4c0cd98fd69ca77fa1d8aaca8fc5ecbb93551f3f577ab4fa81cee86faa950|https://github.com/libarchive/libarchive/releases/download/v3.8.12/libarchive-3.8.12.tar.xz
libffi|3.8.3|configure|ec4eced49619165c5a18a66b00a0a501250e74eb1b0e7b6547c8beabf95a98e2|https://github.com/libffi/libffi/releases/download/v3.8.3/libffi-3.8.3.tar.gz
libgit2|2.0.0|cmake|8abf4c52a1494031a50ba2e9627027dee21a0c8b146b83b4c913eec21d9782f5|https://github.com/libgit2/libgit2/archive/refs/tags/v2.0.0.tar.gz
libiconv|1.18|configure|3b08f5f4f9b4eb82f151a7040bfd6fe6c6fb922efe4b1659c66ea933276965e8|https://ftpmirror.gnu.org/libiconv/libiconv-1.18.tar.gz
libjpeg-turbo|3.1.0|cmake|9564c72b1dfd1d6fe6274c5f95a8d989b59854575d4bbee44ade7bc17aa9bc93|https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/3.1.0/libjpeg-turbo-3.1.0.tar.gz
libpng|1.6.59|configure|2540302a1844ad2b2b501977abecfa850f265f97b78f065a712ab4074a89f5b5|https://github.com/pnggroup/libpng/archive/refs/tags/v1.6.59.tar.gz
libsndfile|1.2.2|cmake|3799ca9924d3125038880367bf1468e53a1b7e3686a934f098b7e1d286cdb80e|https://github.com/libsndfile/libsndfile/releases/download/1.2.2/libsndfile-1.2.2.tar.xz
libsodium|1.0.23|configure|7a43b97568d3a6b6dbfe1ccef8f13a7a0a04d8ec06499c0353014d5bfe47adf4|https://github.com/jedisct1/libsodium/releases/download/1.0.23-RELEASE/libsodium-1.0.23.tar.gz
libuv|1.53.0|cmake|cb0d6dd2128d5a95bd242c6cc982a24fe608fa93da57b6b4ec763b0018c53e64|https://dist.libuv.org/dist/v1.53.0/libuv-v1.53.0.tar.gz
libvpx|1.15.0|own configure|e935eded7d81631a538bfae703fd1e293aad1c7fd3407ba00440c95105d2011e|https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.0.tar.gz
libwebp|1.6.0|configure|e4ab7009bf0629fd11982d4c2aa83964cf244cffba7347ecd39019a9e38c4564|https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-1.6.0.tar.gz
libxml2|2.13.5|configure|74fc163217a3964257d3be39af943e08861263c4231f9ef5b496b6f6d4c7b2b6|https://download.gnome.org/sources/libxml2/2.13/libxml2-2.13.5.tar.xz
lua|5.4.7|make|9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30|https://www.lua.org/ftp/lua-5.4.7.tar.gz
lz4|1.12.0|make|90da509d3f0e5d4c6457ab1046a32c986a8e0785ab899086df1cffbcc2220954|https://github.com/lz4/lz4/releases/download/v1.12.0/lz4-1.12.0.tar.gz
mpv|0.42.0|meson|bcfebbfa2b65a6d88dc97ea18117831072373e38b5785a2afb874ed4df5070dd|https://github.com/mpv-player/mpv/archive/refs/tags/v0.42.0.tar.gz
nasm|3.02|configure|87336eba53b4acfe917424ab5d500d2b0054d9f5148d35c2273ccf2cfb712f0d|https://www.nasm.us/pub/nasm/releasebuilds/3.02/nasm-3.02.tar.xz
nginx|1.31.11|own configure|70a9423c0adb82c6092ce2aed7b724c0fb5a50ca15749b1be36f5d76eb19915e|https://github.com/nginx/nginx/releases/download/release-1.31.11/nginx-1.31.11.tar.gz
ninja|1.13.2|cmake|974d6b2f4eeefa25625d34da3cb36bdcebe7fbce40f4c16ac0835fd1c0cbae17|https://github.com/ninja-build/ninja/archive/refs/tags/v1.13.2.tar.gz
openssl|3.4.0|perl|e15dda82fe2fe8139dc2ac21a36d4ca01d5313c75f99f46c4e8a27709b7294bf|https://github.com/openssl/openssl/releases/download/openssl-3.4.0/openssl-3.4.0.tar.gz
openttd|16.0|cmake|99f0832d6f748a9e3cb1a47b0dbfc5f643e37bf50e5fa74316c88d4cad305f0b|https://github.com/OpenTTD/OpenTTD/archive/refs/tags/16.0.tar.gz
opus|1.5.2|configure|65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1|https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz
pcre2|10.44|configure|d34f02e113cf7193a1ebf2770d3ac527088d485d4e047ed10e5d217c6ef5de96|https://github.com/PCRE2Project/pcre2/releases/download/pcre2-10.44/pcre2-10.44.tar.bz2
postgresql|18.7|meson|441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd|https://ftp.postgresql.org/pub/source/v18.7/postgresql-18.7.tar.bz2
qbittorrent|5.3.2|cmake|91a6b492794def6658d4e5a88cf96ef07bc3b016d1571c84b51942b6a953c72f|https://github.com/qbittorrent/qBittorrent/releases/download/release-5.3.2/qbittorrent-5.3.2.tar.xz
sdl3|3.4.22|cmake|60311d7eb782ba4db8dcf29c01c25e04071973a464a31dd96016dcdbe3ec9427|https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-3.4.22.tar.gz
sqlite|3.47.2|configure|f1b2ee412c28d7472bc95ba996368d6f0cdcf00362affdadb27ed286c179540b|https://www.sqlite.org/2024/sqlite-autoconf-3470200.tar.gz
tenacity|1.3.5|cmake|0446e14e09046a0c72d0fdfbbf3823a2ba3451204de7b93f715cc4fe2333e781|https://codeberg.org/tenacityteam/tenacity/releases/download/v1.3.5/tenacity-1.3.5-src.tar.gz
vim|9.2.1603|make|0618ec1f8e0b09de2ecc7f5ebf79d3633377b749072df1e14247924d66815556|https://github.com/vim/vim/archive/refs/tags/v9.2.1603.tar.gz
xz|5.8.5|configure|7393bd41ebac79c9817547f27b599a55db5574978f5902453f5a9e6665fec789|https://github.com/tukaani-project/xz/releases/download/v5.8.5/xz-5.8.5.tar.gz
zlib|1.3.1|cmake|9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23|https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz
'

# What a project needs besides a compiler comes from conda-forge.
need() { organic add --yes "$@"; } # (jq's autoconf is built from GNU's source)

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
b_curl() { need perl && autotools_build --with-schannel --without-libpsl --disable-shared && t_curl; }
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
b_openssl_cl() { need perl nasm && perl Configure VC-WIN64A --prefix="$inst" no-tests no-docs && nmake && nmake install_sw && "$inst/bin/openssl" version; }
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

# Libraries that bring no program: MODULE HEADER EXPRESSION links one with what
# was installed and prints the number, which has to be the last argument.
# (HEADER with its <>. MODULE is pkg-config's name for it, or the options themselves.)
number() {
    local flags=$1
    printf '#include <stdio.h>\n#include %s\nint main(void) { printf("%%ld\\n", (long)(%s)); return 0; }\n' "$2" "$3" >number.c
    export PKG_CONFIG_PATH="$inst/lib/pkgconfig;$inst/share/pkgconfig;$inst/libdata/pkgconfig"
    case $flags in -*) ;; *) flags=$(pkg-config --cflags --libs "$1") || return ;; esac
    case $CC in
        cl) cl -nologo -MD number.c $flags -Fenumber.exe ;;
        # (the C runtime as a DLL, with CMake's options for that)
        clang*) $CC -D_DLL -D_MT -Xclang --dependent-lib=msvcrt -nostartfiles -nostdlib number.c -o number.exe $flags ;;
        *) $CC number.c -o number.exe $flags ;;
    esac && [ "$(PATH="$inst/bin:$PWD/.libs:$PATH" ./number)" = "$4" ] && echo "$1 works"
}
b_fftw() { autotools_build --with-our-malloc --enable-shared --enable-sse2 --enable-avx2 --disable-fortran && ./tests/bench --verify 60 --verify 64x9 && number fftw3 '<fftw3.h>' 'fftw_alignment_of((double *)16)' 0; }
b_fftw_cl() { cmake_build -DENABLE_AVX2=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5 && # (its CMakeLists.txt is from 2017)
    number fftw3 '<fftw3.h>' 'fftw_alignment_of((double *)16)' 0; }
b_fftw_clang() { b_fftw_cl; }
b_freetype() { autotools_build --with-zlib=no --with-bzip2=no --with-png=no --with-harfbuzz=no --with-brotli=no && t_freetype; }
b_freetype_clang() { b_freetype_cl; }
b_freetype_cl() { cmake_build -DFT_DISABLE_ZLIB=ON -DFT_DISABLE_BZIP2=ON -DFT_DISABLE_PNG=ON -DFT_DISABLE_HARFBUZZ=ON -DFT_DISABLE_BROTLI=ON && t_freetype; }
t_freetype() { number freetype2 '<ft2build.h>
#include FT_FREETYPE_H' 'FT_MulDiv(6, 14, 2)' 42; }
b_gmp() { export CC="$CC -std=gnu17" # (its configure is older than C23)
    autotools_build --enable-cxx && make -j"$jobs" -C tests/mpz check && t_gmp; }
t_gmp() { number gmp '<gmp.h>' 'mpn_popcount((mp_limb_t[]){0xff}, 1)' 8; }
b_gmp_clang() { export CC="clang -std=gnu17" && autotools_build && t_gmp; } # (its tests need MinGW's unistd.h)
b_gmp_cl() { return 77; } # GNU assembler and compiler only
b_libffi() { autotools_build --disable-docs && t_libffi; }
b_libffi_clang() { export CC="clang -DFFI_STATIC_BUILD" && autotools_build --disable-docs --disable-shared && t_libffi; }
b_libffi_cl() { # README.md; its libtool can't install what cl made
    export CPP='cl -nologo -EP' LD=link
    CC="$PWD/msvcc.sh -m64" CXX="$PWD/msvcc.sh -m64" CPPFLAGS=-DFFI_BUILDING_DLL ./configure --disable-docs --disable-static && make -j"$jobs" &&
        cd x86_64-* && number '-Iinclude .libs/libffi-8.lib' '<ffi.h>' 'ffi_type_double.size' 8
}
t_libffi() { number libffi '<ffi.h>' 'ffi_type_double.size' 8; }
b_libpng() { need zlib && autotools_build && ./pngtest pngtest.png && number libpng16 '<png.h>' 'png_access_version_number()' 10659; }
b_libpng_clang() { b_libpng_cl; }
b_libpng_cl() { need zlib && cmake_build && ./b/pngtest pngtest.png && number "-I$inst/include $inst/lib/libpng16.lib" '<png.h>' 'png_access_version_number()' 10659; }
b_libsodium() { autotools_build && make -j"$jobs" check TESTS='aead_aes256gcm.exe box.exe sign.exe' && number libsodium '<sodium.h>' 'sodium_init() + crypto_hash_sha256_bytes()' 32; }
b_libsodium_clang() { return 77; } # its configure is for MinGW
b_libsodium_cl() { # builds/msvc
    unset CC CXX
    cl >/dev/null 2>&1
    case $VCToolsVersion in 14.[34]*) set v143 ;; *) set v145 ;; esac
    msbuild builds/msvc/vs2022/libsodium/libsodium.vcxproj -m -v:m -p:Configuration=ReleaseDLL -p:Platform=x64 -p:PlatformToolset="$1" && find bin -name libsodium.dll | grep .
}
b_libuv() { cmake_build -DLIBUV_BUILD_TESTS=OFF && number libuv '<uv.h>' 'uv_version() >> 8' $(((1 << 8) + 53)); }
b_libwebp() { autotools_build --disable-png --disable-jpeg --disable-tiff --disable-gif --disable-gl --disable-sdl && t_libwebp "$inst/bin"; }
b_libwebp_clang() { cmake_build && t_libwebp "$inst/bin"; }
b_libwebp_cl() { nmake -f Makefile.vc CFG=release-static RTLIBCFG=dynamic OBJDIR=output && t_libwebp output/release-static/x64/bin; }
t_libwebp() { "$1/dwebp" examples/test.webp -bmp -o 1.bmp && "$1/cwebp" -lossless 1.bmp -o t.webp && "$1/dwebp" t.webp -bmp -o 2.bmp && cmp 1.bmp 2.bmp; }
b_lz4() { make -j"$jobs" && make install PREFIX="$inst" && t_lz4; }
b_lz4_cl() { cmake_build -S build/cmake && t_lz4; }
t_lz4() { seq 10000 | "$inst/bin/lz4" | "$inst/bin/lz4" -d | cmp - <(seq 10000) && number liblz4 '<lz4.h>' 'LZ4_versionNumber()' 11200; }
b_nasm() { need perl && autotools_build && t_nasm "$inst/bin/nasm"; }
b_nasm_clang() { return 77; } # its headers aren't for Microsoft's, and for cl it needs a macro
b_nasm_cl() { need perl && export CL=-D_AMD64_ && nmake -f Mkfiles/msvc.mak && t_nasm ./nasm; }
t_nasm() { printf 'bits 64\nmov eax, 42\nret\n' >t.asm && "$1" -f bin -o t.bin t.asm && od -An -tx1 t.bin | grep 'b8 2a 00 00 00 c3'; }
b_nginx() { # https://nginx.org/en/docs/howto_build_on_win32.html, which asks for MSYS
    ./configure --with-cc="$CC" --prefix= --conf-path=conf/nginx.conf --pid-path=logs/nginx.pid --http-log-path=logs/access.log --error-log-path=logs/error.log --sbin-path=nginx.exe --http-client-body-temp-path=temp/client_body_temp --http-proxy-temp-path=temp/proxy_temp --http-fastcgi-temp-path=temp/fastcgi_temp --http-scgi-temp-path=temp/scgi_temp --http-uwsgi-temp-path=temp/uwsgi_temp --with-cc-opt=-DFD_SETSIZE=1024 --without-http_rewrite_module --without-http_gzip_module && "${1:-make}" && t_nginx
}
b_nginx_cl() { b_nginx nmake; }
t_nginx() { # serve a page
    mkdir -p logs temp && sed -i 's/listen *80;/listen 127.0.0.1:18099;/' conf/nginx.conf || return
    ./objs/nginx -p . &
    sleep 2
    curl -s http://127.0.0.1:18099/ | grep 'Welcome to nginx'
    local st=$?
    ./objs/nginx -p . -s stop
    return $st
}
b_ninja() { cmake_build -DBUILD_TESTING=OFF && "$inst/bin/ninja" --version | grep '^1\.13'; }
b_postgresql_clang() { return 77; } # finds no C99 with Microsoft's complex.h
b_postgresql() {
    need uv ninja perl flex bison && uvx meson setup b --prefix="$inst" --buildtype release -Dicu=disabled -Dreadline=disabled -Dnls=disabled -Dtap_tests=disabled -Dplperl=disabled -Dplpython=disabled -Dpltcl=disabled -Ddocs=disabled -Dssl=none -Dlz4=disabled -Dzstd=disabled -Dzlib=disabled && ninja -C b && ninja -C b install && t_postgresql
}
t_postgresql() { # a database, a server and a question
    local b=$inst/bin st
    "$b/initdb" -D "$inst/data" -U me -A trust && "$b/pg_ctl" -D "$inst/data" -o '-p 15439' -l server.log -w start || { cat server.log; return 1; }
    "$b/psql" -p 15439 -h 127.0.0.1 -U me -Atc 'select 6 * 7' postgres | grep '^42'
    st=$?
    "$b/pg_ctl" -D "$inst/data" -m fast -w stop
    return $st
}
b_sdl3() { cmake_build -DSDL_TESTS=OFF -DSDL_TEST_LIBRARY=OFF && number sdl3 '<SDL3/SDL_version.h>' 'SDL_GetVersion()' 3004022; }

# These use other libraries, which organic gets.
b_cairo() { need uv ninja libpng zlib freetype fontconfig pixman glib && uvx meson setup b --prefix="$inst" --buildtype release -Dtests=disabled -Dfontconfig=enabled -Dfreetype=enabled -Dpng=enabled -Dglib=enabled && ninja -C b && ninja -C b install && number cairo '<cairo.h>' 'cairo_version()' 11806; }
b_cairo_clang() { return 77; } # its C++11 is too old for Visual Studio's headers, which cl doesn't mind
b_harfbuzz() { need uv ninja freetype && uvx meson setup b --prefix="$inst" --buildtype release -Dfreetype=enabled -Dglib=disabled -Dcairo=disabled -Dicu=disabled -Dtests=disabled -Ddocs=disabled && ninja -C b && ninja -C b install && number harfbuzz '<hb.h>' 'hb_version_atleast(15, 2, 0)' 1; }
b_libarchive() {
    export ac_cv_header_regex_h=no # (some gccs for Windows have it without the library)
    need zlib bzip2 xz zstd lz4 libxml2 openssl && autotools_build --without-nettle --disable-static && t_libarchive
}
b_libarchive_clang() { return 77; } # puts its manifest in twice then
b_libarchive_cl() { need zlib bzip2 xz zstd lz4 libxml2 openssl && cmake_build -DENABLE_TEST=OFF && t_libarchive; }
t_libarchive() { seq 10000 >t.txt && "$inst/bin/bsdtar" --zstd -cf t.tzst t.txt && "$inst/bin/bsdtar" -xOf t.tzst | cmp - t.txt; }
b_libgit2() { need libssh2 openssl zlib && cmake_build -DBUILD_TESTS=OFF -DUSE_SSH=libssh2 && "$inst/bin/git2" init repo && [ -f repo/.git/HEAD ]; }
b_libgit2_clang() { return 77; } # -fPIC, which clang doesn't take for Windows
b_libsndfile() { need libflac libogg libvorbis libopus lame mpg123 && cmake_build -DBUILD_SHARED_LIBS=ON -DENABLE_MPEG=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5 && t_libsndfile; } # (its CMakeLists.txt is from 2022)
t_libsndfile() { # a sound to FLAC and back, and to MP3
    { printf '.snd\0\0\0\30\377\377\377\377\0\0\0\3\0\0\254\104\0\0\0\1'; seq 20000 | head -c 88200; } >t.au
    "$inst/bin/sndfile-convert" t.au t.flac && "$inst/bin/sndfile-convert" t.flac 2.au && tail -c 88200 2.au | cmp - <(tail -c 88200 t.au) && "$inst/bin/sndfile-convert" t.au t.mp3
}

# Programs with many libraries. What is run keeps its settings in the build's folder.
b_keepassxc() { need cmake ninja botan minizip libqrencode qt6-main readline zlib && cmake -G Ninja -B b -DCMAKE_BUILD_TYPE=Release -DWITH_TESTS=OFF -DKPXC_FEATURE_DOCS=OFF -DQRENCODE_LIBRARY_DEBUG="$PWD/.organic/env/Library/lib/qrencode.lib" && ninja -C b && t_keepassxc; } # (it wants a debug one too)
b_keepassxc_gcc() { return 77; } # Qt's ready-made libraries are C++ made with MSVC
t_keepassxc() { # a database with a password, and its contents
    export KPXC_CONFIG=$PWD/c.ini KPXC_CONFIG_LOCAL=$PWD/l.ini
    local cli=b/src/cli/keepassxc-cli
    printf 'secret\nsecret\n' | $cli db-create -p t.kdbx && printf 'secret\n' | $cli mkdir t.kdbx things && printf 'secret\n' | $cli ls t.kdbx | grep things
}
b_mpv_clang() { export CC_LD=lld-link CXX_LD=lld-link WINDRES=llvm-rc && b_mpv; } # DOCS/compile-windows.md
b_mpv_cl() { return 77; } # its C isn't for cl, says the same
b_mpv() { need uv ninja ffmpeg libass libplacebo && uvx meson setup b --prefix="$inst" --buildtype release -Dlua=disabled -Djavascript=disabled && ninja -C b && ./b/mpv --no-config --version | grep '^mpv v0.42'; }
b_openttd() { need cmake ninja zlib liblzma-devel lzo libpng opusfile soxr && cmake -G Ninja -B b -DCMAKE_BUILD_TYPE=Release && ninja -C b && (cd b && ./openttd_test); }
b_openttd_gcc() { return 77; } # takes only static libraries with MinGW (cmake/Static.cmake)
b_qbittorrent() { need cmake ninja 'libboost-devel<1.93' openssl qt6-main zlib libtorrent && # (1.93 is broken for the first cl 19.50)
    cmake -G Ninja -B b -DCMAKE_BUILD_TYPE=Release && ninja -C b && t_qbittorrent; }
b_qbittorrent_gcc() { return 77; } # Qt, as above
b_qbittorrent_clang() { return 77; } # its -Werror doesn't allow Qt's __FUNCSIG__
t_qbittorrent() { # without a window, in portable mode
    mkdir -p b/profile
    QT_QPA_PLATFORM=offscreen ./b/qbittorrent &
    sleep 5
    kill $!
    grep -r 'qBittorrent v5' b/profile/qBittorrent/data/logs
}
b_tenacity() { # with ASIO (GPL-3.0), which vcpkg builds into PortAudio
    need cmake expat lame libflac libid3tag libmad libogg libsndfile libsqlite libvorbis portmidi soundtouch soxr twolame wxwidgets zlib 'portaudio[asio]' &&
        cmake -B b -DVCPKG=OFF -DSCCACHE=OFF -DCCACHE=OFF && cmake --build b --config Release -- -m -v:m && # (with Ninja it copies no runtime, and fails)
        number portaudio-2.0 '<pa_asio.h>' 'PaAsio_GetAvailableBufferSizes != 0' 1 && t_tenacity
}
b_tenacity_gcc() { return 77; } # Visual Studio's generator means cl
b_tenacity_clang() { return 77; }
t_tenacity() {
    local exe=$(find b -iname 'tenacity.exe' | head -1)
    mkdir -p "${exe%/*}/Portable Settings"
    # (Else it asks in a window whether project files are to open with it, before it does anything else.)
    echo WantAssociateFiles=0 >"${exe%/*}/Portable Settings/tenacity.cfg" && timeout 60 "$exe" --version | grep 'v1.3.5'
}

b_vim() { cd src && make -f Make_ming.mak -j"$jobs" CC="$CC" CXX="$CXX" GUI=no OLE=no && t_vim; }
b_vim_clang() { return 77; } # its makefile is for MinGW
b_vim_cl() { cd src && nmake -f Make_mvc.mak GUI=no OLE=no && t_vim; }
t_vim() { ./vim -Nu NONE -i NONE -es -c 'call writefile([string(6 * 7)], "t.txt")' -c 'qa!' </dev/null; grep 42 t.txt; }

if [ -n "$build" ]; then
    inst=$work/$dir/i
    cd "$dir/src" && "$build"
    exit
fi
limit=${LIMIT:-3600}
failed=0
while IFS='|' read -r name version system sha url; do
    [ -n "$name" ] || continue
    case $name in keepassxc | mpv | openttd | qbittorrent | tenacity) part=programs ;; *) part=others ;; esac
    [ $# = 0 ] || case " $* " in *" $name "* | *" $part "*) ;; *) continue ;; esac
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
    (sleep $((limit - 5)) && { ps -eo pid,ppid,args; echo; tasklist -v; } >"$dir.running") 2>/dev/null &
    timeout -k 10 "$limit" "$BASH" "$self" -w "$work" -1 "$dir" "$build" "$compiler" >"$dir.log" 2>&1 </dev/null
    status=$?
    kill $! 2>/dev/null
    case $status in
        0) result=ok ;;
        124 | 137)
            { echo "=== stopped after $limit s. Running at the end:"; cat "$dir.running"; } >>"$dir.log"
            result=FAILED failed=1 ;;
        77) printf '%-14s %-8s %-14s %-6s skipped     -\n' "$name" "$version" "$system" "$compiler"; continue ;;
        *) result=FAILED failed=1 ;;
    esac
    printf '%-14s %-8s %-14s %-6s %-7s %4ss\n' "$name" "$version" "$system" "$compiler" "$result" $((SECONDS - start))
done <<<"$list"
exit $failed
