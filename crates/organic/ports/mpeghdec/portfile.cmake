# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO Fraunhofer-IIS/mpeghdec
  REF r4.0.1
  SHA512 5517cc53e19129f9640d00a44deac1ae0f13956aad7bf399510a87d8ec776f95b6f27304b6ccf74ec8034525e648e00c1e03cf5599c0e862475750281e03e0ef
)
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -Dmpeghdec_BUILD_BINARIES=OFF
    -Dmpeghdec_BUILD_DOC=OFF
    -DCMAKE_INSTALL_DATAROOTDIR=lib
)
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # These are for GCC: there is no m.lib.
  file(GLOB pcs "${CURRENT_PACKAGES_DIR}/lib/pkgconfig/*.pc" "${CURRENT_PACKAGES_DIR}/debug/lib/pkgconfig/*.pc")
  foreach(pc ${pcs})
    file(READ "${pc}" text)
    foreach(flag -lm -openmp -fopenmp)
      string(REGEX REPLACE " ${flag}([ \r\n])" "\\1" text "${text}")
    endforeach()
    file(WRITE "${pc}" "${text}")
  endforeach()
endif()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE.txt")
