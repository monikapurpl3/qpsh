cmake_minimum_required(VERSION 3.20)
project(openapv LANGUAGES C)
include(unix.cmake)
include(GenerateExportHeader)

if(CMAKE_SYSTEM_PROCESSOR MATCHES "ARM64|aarch64")
  add_compile_definitions(ARM=1)
  set(simd neon)
else()
  add_compile_definitions(X86=1)
  set(simd sse avx)
endif()
file(GLOB lib src/*.c)
foreach(s IN LISTS simd)
  file(GLOB f src/${s}/*.c)
  list(APPEND lib ${f})
endforeach()
if(NOT MSVC AND "sse" IN_LIST simd)
  file(GLOB sse src/sse/*.c)
  file(GLOB avx src/avx/*.c)
  set_source_files_properties(${sse} PROPERTIES COMPILE_OPTIONS "-msse4.1")
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "-mavx2")
endif()

set(gen "${CMAKE_CURRENT_BINARY_DIR}/gen/oapv")
organic_library(oapv
  VERSION 1.1.4.0
  DESCRIPTION "Advanced Professional Video codec"
  SOURCES ${lib}
  INCLUDES "${gen}" "${CMAKE_CURRENT_BINARY_DIR}/gen" inc src src/sse src/avx src/neon
  DEFINES _IS64BIT
  HEADERS inc/oapv.h "${gen}/oapv_exports.h"
  HEADER_DIR oapv
  CFLAGS -I\${includedir}/oapv)
set_target_properties(oapv PROPERTIES WINDOWS_EXPORT_ALL_SYMBOLS OFF)
generate_export_header(oapv BASE_NAME OAPV EXPORT_FILE_NAME "${gen}/oapv_exports.h")
