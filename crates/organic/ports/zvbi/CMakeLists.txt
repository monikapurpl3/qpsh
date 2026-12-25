cmake_minimum_required(VERSION 3.20)
project(zvbi LANGUAGES C)
include(unix.cmake)

find_package(PNG REQUIRED)
set(threads "")
if(NOT MSVC)
  find_package(Threads REQUIRED)
  set(threads Threads::Threads)
endif()

# The fonts, made by the project's own small program.
add_executable(xbmfont src/xbmfont.c)
foreach(f ccfont2 wstfont2)
  add_custom_command(OUTPUT src/${f}.xbm
    COMMAND xbmfont < "${CMAKE_CURRENT_SOURCE_DIR}/src/${f}.glyphs" > "${CMAKE_CURRENT_BINARY_DIR}/src/${f}.xbm"
    DEPENDS xbmfont src/${f}.glyphs)
  list(APPEND fonts "${CMAKE_CURRENT_BINARY_DIR}/src/${f}.xbm")
endforeach()
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/src/site_def.h" "")
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/site_def.h" "")
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/src/config.h" "#define PACKAGE \"zvbi\"
#define VERSION \"0.2.47\"
#define HAVE_ICONV 1
#define ICONV_CONST
#define HAVE_LIBPNG 1
#define HAVE_S64_U64 1
#define HAVE_LOG2 1
#define HAVE_WINSOCK2_H 1
")
if(MINGW)
  file(APPEND "${CMAKE_CURRENT_BINARY_DIR}/src/config.h" "#define HAVE_SINCOS 1\n")
endif()
set(lib bit_slicer cache caption cc608_decoder conv dvb_mux dvb_demux event exp-html exp-templ exp-txt exp-vtx export hamm idl_demux inout io-bktr io-dvb io-sim io-v4l io-v4l2 io-v4l2k lang misc packet teletext packet-830 page_table pdc pfc_demux proxy-client raw_decoder sampling_par search sliced_filter tables trigger ure vbi vps wss xds_demux decoder exp-gfx strptime)
list(TRANSFORM lib PREPEND src/)
list(TRANSFORM lib APPEND .c)
organic_library(zvbi
  VERSION 0.2.47
  DESCRIPTION "VBI capturing and decoding library"
  SOURCES ${lib} ${fonts} iconv/win_iconv.c
  INCLUDES "${CMAKE_CURRENT_BINARY_DIR}/src" src . iconv
  DEFINES HAVE_CONFIG_H _REENTRANT _GNU_SOURCE _USE_MATH_DEFINES _CRT_SECURE_NO_WARNINGS
    # win_iconv.c: UTF-16 and UCS-2 are little endian.
    GLIB_COMPILATION
    # Not to be taken for another iconv in the same program.
    iconv=zvbi_iconv iconv_open=zvbi_iconv_open iconv_close=zvbi_iconv_close iconvctl=zvbi_iconvctl
  LIBS PNG::PNG ${threads} ws2_32
  REQUIRES libpng
  HEADERS src/libzvbi.h)
if(MSVC AND BUILD_SHARED_LIBS)
  # WINDOWS_EXPORT_ALL_SYMBOLS leaves out constants.
  foreach(table bit_reverse hamm8_fwd hamm8_inv hamm24_inv_par)
    target_link_options(zvbi PRIVATE "/EXPORT:_vbi_${table},DATA")
  endforeach()
endif()
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/zvbi.pc" DESTINATION lib/pkgconfig RENAME zvbi-0.2.pc)
