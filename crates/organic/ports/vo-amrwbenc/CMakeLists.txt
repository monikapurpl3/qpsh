cmake_minimum_required(VERSION 3.20)
project(vo-amrwbenc LANGUAGES C)
include(unix.cmake)

file(GLOB enc amrwbenc/src/*.c)
organic_library(vo-amrwbenc
  VERSION 0.1.3
  DESCRIPTION "VisualOn AMR-WB encoder library"
  SOURCES wrapper.c common/cmnMemory.c ${enc}
  INCLUDES amrwbenc/inc common/include
  HEADERS enc_if.h
  HEADER_DIR vo-amrwbenc
  SYMBOLS vo-amrwbenc.sym)
