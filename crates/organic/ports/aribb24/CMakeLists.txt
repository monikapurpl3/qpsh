cmake_minimum_required(VERSION 3.20)
project(aribb24 LANGUAGES C)
include(unix.cmake)

find_package(PNG REQUIRED)
organic_library(aribb24
  VERSION 1.0.3
  DESCRIPTION "ARIB B24 captions decoder"
  SOURCES src/aribb24.c src/decoder.c src/parser.c src/md5.c src/drcs.c
  INCLUDES src
  DEFINES HAVE_PNG
  LIBS PNG::PNG
  REQUIRES libpng
  HEADERS src/aribb24/decoder.h src/aribb24/parser.h src/aribb24/bits.h src/aribb24/aribb24.h
  HEADER_DIR aribb24)
