# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO pkuvcl/davs2
  REF 1.7
  SHA512 273ec948a045941ed4fda0191cdffc821ded225a89f0d0c9408fea86ae61202a9fc9f41d601a95cc18a4f2a93a81d0fcb1e6c5e70a3d334e76a9e309abbc5f55
)
# Current nasm wants the register's right size.
vcpkg_replace_string("${SOURCE_PATH}/source/common/x86/ipfilter8.asm" "movd        r4, m0" "movd        r4d, m0")
vcpkg_replace_string("${SOURCE_PATH}/source/common/x86/ipfilter8.asm" "movd        r4,        m2" "movd        r4d,       m2")
vcpkg_replace_string("${SOURCE_PATH}/source/common/x86/ipfilter8.asm" "movd        r4, %2" "movd        r4d, %2")
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
vcpkg_find_acquire_program(NASM)
get_filename_component(NASM_DIR "${NASM}" DIRECTORY)
vcpkg_add_to_path("${NASM_DIR}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING")
