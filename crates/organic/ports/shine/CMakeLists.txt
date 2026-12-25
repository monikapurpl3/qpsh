cmake_minimum_required(VERSION 3.20)
project(shine LANGUAGES C)
include(unix.cmake)

file(GLOB lib src/lib/*.c)
organic_library(shine
  VERSION 4.0.1
  DESCRIPTION "Fixed-point MP3 encoder"
  SOURCES ${lib}
  HEADERS src/lib/shine.h src/lib/layer3.h
  HEADER_DIR shine
  SYMBOLS libshine.sym)
