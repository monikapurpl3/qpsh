# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO nkoriyama/aribb24
  REF v1.0.3
  SHA512 622cc0c3928fd6db0b5ab3921f27348c956af20f8c0133ad5d9bf4de3d199077d9f23cc86ae149a9f0d13c7ee5906ec95de3fb8388207160cebd1f0c59078c8f
)
# Standard types in place of unistd.h's ssize_t, which MSVC doesn't have.
vcpkg_replace_string("${SOURCE_PATH}/src/aribb24/bits.h" "#include <unistd.h>" "#include <stddef.h>\n#include <stdint.h>")
vcpkg_replace_string("${SOURCE_PATH}/src/aribb24/bits.h" "ssize_t" "ptrdiff_t")
# 2 shades take one bit, not sqrt(2) rounded up: that read into the text.
vcpkg_replace_string("${SOURCE_PATH}/src/parser.c" "ceil( sqrt(" "ceil( log2(")
vcpkg_replace_string("${SOURCE_PATH}/src/drcs.c" "ceil( sqrt(" "ceil( log2(")
# Else only the first caption after each management packet is read.
vcpkg_replace_string("${SOURCE_PATH}/src/parser.c" "    free( p_parser->psz_subtitle_data );
    p_parser->i_subtitle_data_size = 0;" "    free( p_parser->psz_subtitle_data );
    p_parser->i_data_unit_size = 0;
    p_parser->i_subtitle_data_size = 0;")
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING")
