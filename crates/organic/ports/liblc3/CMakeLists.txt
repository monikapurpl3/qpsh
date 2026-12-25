cmake_minimum_required(VERSION 3.20)
project(liblc3 LANGUAGES C)
include(unix.cmake)

file(GLOB lib src/*.c)
organic_library(lc3
  VERSION 1.1.3
  DESCRIPTION "LC3 codec"
  SOURCES ${lib}
  INCLUDES include
  HEADERS include/lc3.h include/lc3_cpp.h include/lc3_private.h)
