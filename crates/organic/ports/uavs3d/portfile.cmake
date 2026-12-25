# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO uavs3/uavs3d
  REF 0e20d2c291853f196c68922a264bcd8471d75b68
  SHA512 cb5ad29e79a436da403e8b77b14e38e69a542ea04a2e48e478bba951d097368775250e9efb04a9eab9434987d4cbdb21f74a7a0ac3f072f3b08ccd570b94b99a
)
# What version.sh makes from the git history.
file(WRITE "${SOURCE_PATH}/version.h" "#define VER_MAJOR 1
#define VER_MINOR 2
#define VER_BUILD 0
#define VERSION_TYPE \"release\"
#define VERSION_STR \"1.2.0\"
#define VERSION_SHA1 \"0e20d2c\"
")
vcpkg_replace_string("${SOURCE_PATH}/source/CMakeLists.txt" "execute_process(COMMAND sh" "#execute_process(COMMAND sh")
# It installs the import library alone.
vcpkg_replace_string("${SOURCE_PATH}/source/CMakeLists.txt" "install(TARGETS uavs3d LIBRARY" "install(TARGETS uavs3d RUNTIME DESTINATION bin LIBRARY")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -DCOMPILE_10BIT=1
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5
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
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING")
