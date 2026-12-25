cmake_minimum_required(VERSION 3.20)
project(xavs2 LANGUAGES C CXX ASM_NASM)
include(unix.cmake)

file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/gen/version.h" "#define VER_MAJOR 1
#define VER_MINOR 4
#define VER_BUILD 0
#define VER_SHA_STR \"\"
#define XVERSION VER_MAJOR, VER_MINOR, VER_BUILD
#define XVERSION_STR \"1.4\"
#define XBUILD_TIME \"\"
")
if(MINGW)
  # The settings the project has for MSVC are right for MinGW too.
  file(READ source/configw.h config)
  string(REPLACE "#if defined(__ICL) || defined(_MSC_VER)" "#if 1" config "${config}")
  file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/gen/config.h" "${config}")
endif()
file(GLOB asm source/common/x86/*.asm)
list(FILTER asm EXCLUDE REGEX "x86inc|x86util")
set_source_files_properties(${asm} PROPERTIES COMPILE_OPTIONS "-I${CMAKE_CURRENT_SOURCE_DIR}/source/common/x86/;-w-macro-params-legacy;-w-all")
file(GLOB sse source/common/vec/*.c)
file(GLOB avx source/common/vec/*avx*.c)
list(REMOVE_ITEM sse ${avx})
if(NOT MSVC)
  # Function pointers of slightly different types, now an error by default.
  add_compile_options($<$<COMPILE_LANGUAGE:C>:-Wno-incompatible-pointer-types>)
endif()
if(MSVC)
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "/arch:AVX2")
else()
  set_source_files_properties(${sse} PROPERTIES COMPILE_OPTIONS "-msse4.2")
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "-mavx2")
endif()
add_compile_definitions(HIGH_BIT_DEPTH=0 BIT_DEPTH=8 ARCH_X86_64=1 STACK_ALIGNMENT=16)

file(GLOB lib source/common/*.c source/encoder/*.c)
organic_library(xavs2
  VERSION 1.4.0
  DESCRIPTION "AVS2 (IEEE 1857.4) encoder library"
  SOURCES ${lib} ${sse} ${avx} ${asm}
  INCLUDES "${CMAKE_CURRENT_BINARY_DIR}/gen" source source/common source/encoder
  DEFINES XAVS2_EXPORTS
  HEADERS source/xavs2.h)
