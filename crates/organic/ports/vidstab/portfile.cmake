# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO georgmartius/vid.stab
  REF v1.1.2
  SHA512 62ecd5732dda9571854472dc98b90aa97111c312c5d09204220cfc1b4e0851c540aec1d95ea7c358b9f1372d78c9e8e54755fd66b490bad2ca19dc40efd0e4be
)
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  file(READ "${CMAKE_CURRENT_LIST_DIR}/files.h" text)
  file(READ "${SOURCE_PATH}/src/serialize.h" header)
  string(FIND "${header}" "#endif" at REVERSE)
  string(SUBSTRING "${header}" 0 ${at} header)
  file(WRITE "${SOURCE_PATH}/src/serialize.h" "${header}${text}#endif\n")
  file(READ "${CMAKE_CURRENT_LIST_DIR}/files.c" text)
  file(APPEND "${SOURCE_PATH}/src/serialize.c" "${text}")
endif()
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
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
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE")
