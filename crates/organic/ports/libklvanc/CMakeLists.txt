cmake_minimum_required(VERSION 3.20)
project(libklvanc LANGUAGES C)
include(unix.cmake)

file(GLOB lib src/*.c)
file(GLOB headers src/libklvanc/*.h)
if(MSVC)
  set(threads "")
  # A GNU C builtin the sources use, as a function.
  file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/parity.c" "int __builtin_parity(unsigned v)
{
  v ^= v >> 16;
  v ^= v >> 8;
  v ^= v >> 4;
  return (0x6996 >> (v & 15)) & 1;
}
")
  list(APPEND lib "${CMAKE_CURRENT_BINARY_DIR}/parity.c")
else()
  find_package(Threads REQUIRED)
  set(threads Threads::Threads)
endif()
organic_library(klvanc
  VERSION 1.7.0
  DESCRIPTION "VANC processing"
  SOURCES ${lib}
  INCLUDES src
  DEFINES KLVANC_BUILD
  LIBS ${threads}
  HEADERS ${headers}
  HEADER_DIR libklvanc)
