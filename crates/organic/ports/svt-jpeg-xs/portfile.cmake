# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO OpenVisualCloud/SVT-JPEG-XS
  REF v0.10.0
  SHA512 e1671ee95fec09bc667061939315a0a1eacfadb68de9a13b6f9fc0193fe59d383b1db5fa9c4eb0d2e5a7cdebdf506b07d080b0ca5b573c957f83114ebdc82ee4
)
vcpkg_find_acquire_program(NASM)
get_filename_component(NASM_DIR "${NASM}" DIRECTORY)
vcpkg_add_to_path("${NASM_DIR}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -DBUILD_APPS=OFF
    -DBUILD_TESTING=OFF
)
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE.md")
