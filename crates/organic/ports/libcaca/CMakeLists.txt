cmake_minimum_required(VERSION 3.20)
project(libcaca LANGUAGES C)
include(unix.cmake)

find_package(ZLIB REQUIRED)
file(GLOB lib caca/*.c caca/codec/*.c)
organic_library(caca
  VERSION 0.99.beta20
  DESCRIPTION "Colour ASCII art library"
  SOURCES ${lib} caca/driver/conio.c caca/driver/ncurses.c caca/driver/null.c caca/driver/raw.c caca/driver/slang.c caca/driver/vga.c caca/driver/win32.c
  INCLUDES build/win32 caca caca/codec
  DEFINES __LIBCACA__ DLL_EXPORT $<$<NOT:$<BOOL:${MSVC}>>:HAVE_VSNPRINTF=1>
  LIBS ZLIB::ZLIB
  REQUIRES zlib
  HEADERS caca/caca.h caca/caca_types.h caca/caca_conio.h caca/caca0.h)
