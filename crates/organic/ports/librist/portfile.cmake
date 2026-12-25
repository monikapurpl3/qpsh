# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_gitlab(
  GITLAB_URL https://code.videolan.org
  OUT_SOURCE_PATH SOURCE_PATH
  REPO rist/librist
  REF v0.2.21
  SHA512 47f0978a0847fc11c65f70e77d441afc27bc39c5346d31b1fa75ab132e92e1e6e14745aa462db3549b0c05e5d3d079855742bdd4b7fbc9c664607f9f742351f2
)
vcpkg_configure_meson(
  SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -Dtest=false
    -Dbuilt_tools=false
    -Dbuiltin_cjson=true
    -Dbuiltin_mbedtls=true
    -Dbuiltin_lz4=true
)
vcpkg_install_meson()
vcpkg_fixup_pkgconfig()
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # -lNAME is NAME.lib to MSVC's linker.
  foreach(d lib debug/lib)
    if(EXISTS "${CURRENT_PACKAGES_DIR}/${d}/librist.lib")
      file(RENAME "${CURRENT_PACKAGES_DIR}/${d}/librist.lib" "${CURRENT_PACKAGES_DIR}/${d}/rist.lib")
    endif()
  endforeach()
endif()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING")
