# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO AcademySoftwareFoundation/openapv
  REF v1.1.4.0
  SHA512 09a5fea0310e4218491d34d77d4544761c4aad04cde808636ccc3b0208ec672774531a6e3db40e77dc4fea2146cb7769f25827f9fcf42fbb487b64ef27150461
)
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE")
