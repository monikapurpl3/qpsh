# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO ARM-software/astc-encoder
  REF 5.7.1
  SHA512 1dcaca86b22e95c49e3c44b94a5132683a2441c130f0e1bb79a9278467e101e4a6c6f8b00dacf62a2d268b2af9873c9153c826491ba8def83f2477bc0ad36277
)
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
# As a number: C has no constants made of others.
file(READ "${SOURCE_PATH}/Source/astcenc.h" text)
string(REGEX REPLACE "(ASTCENC_ALL_FLAGS =)[^;]*;" "\\1 0x7F;" text "${text}")
file(WRITE "${SOURCE_PATH}/Source/astcenc.h" "${text}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE.txt")
