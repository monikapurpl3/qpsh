cmake_minimum_required(VERSION 3.20)
project(libbs2b LANGUAGES C)
include(unix.cmake)

organic_library(bs2b
  VERSION 3.1.0
  DESCRIPTION "Bauer stereophonic-to-binaural DSP library"
  SOURCES src/bs2b.c
  HEADERS src/bs2b.h src/bs2btypes.h src/bs2bversion.h
  HEADER_DIR bs2b
  CFLAGS -I\${includedir}/bs2b)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/bs2b.pc" DESTINATION lib/pkgconfig RENAME libbs2b.pc)
