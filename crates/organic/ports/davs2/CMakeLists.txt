cmake_minimum_required(VERSION 3.20)
project(davs2 LANGUAGES C CXX ASM_NASM)
include(unix.cmake)

file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/gen/version.h" "#define VER_MAJOR 1
#define VER_MINOR 7
#define VER_BUILD 0
#define VER_SHA_STR \"\"
#define XVERSION VER_MAJOR, VER_MINOR, VER_BUILD
#define XVERSION_STR \"1.7\"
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
file(GLOB sse source/common/vec/*.cc)
file(GLOB avx source/common/vec/*avx*.cc)
list(REMOVE_ITEM sse ${avx})
if(MSVC)
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "/arch:AVX2")
else()
  set_source_files_properties(${sse} PROPERTIES COMPILE_OPTIONS "-msse4.2")
  set_source_files_properties(${avx} PROPERTIES COMPILE_OPTIONS "-mavx2")
endif()
add_compile_definitions(HIGH_BIT_DEPTH=0 BIT_DEPTH=8 ARCH_X86_64=1 STACK_ALIGNMENT=16)

file(GLOB lib source/common/*.cc)
organic_library(davs2
  VERSION 1.7.0
  DESCRIPTION "AVS2 (IEEE 1857.4) decoder library"
  SOURCES ${lib} ${sse} ${avx} ${asm}
  INCLUDES "${CMAKE_CURRENT_BINARY_DIR}/gen" source source/common
  DEFINES DAVS2_EXPORTS
  HEADERS source/davs2.h)
