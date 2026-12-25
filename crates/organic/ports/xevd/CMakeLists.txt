cmake_minimum_required(VERSION 3.20)
project(xevd LANGUAGES C)
include(unix.cmake)
include(GenerateExportHeader)

if(CMAKE_SYSTEM_PROCESSOR MATCHES "ARM64|aarch64")
  add_compile_definitions(ARM=1)
  set(simd neon)
else()
  add_compile_definitions(X86=1)
  set(simd sse avx)
endif()
file(GLOB base src_base/xevd.c src_base/xevd_*.c)
file(GLOB main src_base/xevd_*.c src_main/xevdm.c src_main/xevdm_*.c)
foreach(s IN LISTS simd)
  file(GLOB b src_base/${s}/*.c)
  file(GLOB m src_main/${s}/*.c)
  list(APPEND base ${b})
  list(APPEND main ${b} ${m})
endforeach()
if(NOT MSVC AND "sse" IN_LIST simd)
  file(GLOB sse src_base/sse/*.c src_main/sse/*.c)
  file(GLOB avx src_base/avx/*.c src_main/avx/*.c)
  set_source_files_properties(${sse} PROPERTIES COMPILE_OPTIONS "-msse4.1")
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "-mavx2")
endif()

# xevdb is the baseline profile, xevd the main one. Each has its own headers.
foreach(lib xevdb xevd)
  set(gen "${CMAKE_CURRENT_BINARY_DIR}/${lib}-gen")
  if(lib STREQUAL xevd)
    set(sources ${main})
    set(dirs src_main src_main/sse src_main/avx src_main/neon)
    set(profile main)
  else()
    set(sources ${base})
    set(dirs "")
    set(profile baseline)
  endif()
  organic_library(${lib}
    VERSION 0.8.0
    DESCRIPTION "MPEG-5 EVC decoder, ${profile} profile"
    SOURCES ${sources}
    INCLUDES "${gen}" inc ${dirs} src_base src_base/sse src_base/avx src_base/neon
    HEADERS inc/xevd.h "${gen}/xevd_exports.h"
    HEADER_DIR ${lib}
    CFLAGS -I\${includedir}/${lib})
  set_target_properties(${lib} PROPERTIES WINDOWS_EXPORT_ALL_SYMBOLS OFF)
  generate_export_header(${lib} BASE_NAME XEVD EXPORT_FILE_NAME "${gen}/xevd_exports.h")
endforeach()
