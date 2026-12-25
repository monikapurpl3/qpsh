# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO cacalabs/libcaca
  REF v0.99.beta20
  SHA512 012ab757bd996a7a0302d5b7d9a94c4e7db8532378096529b9617f815fdcd3dbea9c0e3fdfd14a1aeb8936f0b412e38a1bba8b846ab4bc61ca661df6a8d7a332
)
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
# As everyone else has it, so that programs can use both.
vcpkg_replace_string("${SOURCE_PATH}/caca/caca_types.h" "typedef int ssize_t;" "typedef intptr_t ssize_t;")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING")
