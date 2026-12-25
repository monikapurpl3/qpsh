# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO v-novaltd/LCEVCdec
  REF 4.3.2
  SHA512 03f491bf7728789ca54db4d3316fd752a34ef938ec2912851e9d2d7e32a9c38c6b1cccbb91dc6779c5327b8b935923969944812a7af8b4120679a5b74175fe43
)
# The version, which it otherwise asks git for.
foreach(f githash gitlonghash gitdate gitbranch gitversion gitshortversion)
  file(WRITE "${SOURCE_PATH}/.${f}" "")
endforeach()
file(WRITE "${SOURCE_PATH}/.githash" "00000000")
file(WRITE "${SOURCE_PATH}/.gitlonghash" "0000000000")
file(WRITE "${SOURCE_PATH}/.gitversion" "4.3.2")
file(WRITE "${SOURCE_PATH}/.gitshortversion" "4.3.2")
vcpkg_replace_string("${SOURCE_PATH}/cmake/modules/CMakeSetup.cmake" "find_package(Git REQUIRED)" "")
# It loads a DLL of its own by name, which starts with lib when gcc made it.
if(VCPKG_TARGET_IS_MINGW)
  vcpkg_replace_string("${SOURCE_PATH}/src/common/src/shared_library.c" [["%s." VN_SHARED_SUFFIX]] [["lib%s." VN_SHARED_SUFFIX]])
endif()
vcpkg_find_acquire_program(PYTHON3)
string(COMPARE EQUAL "${VCPKG_CRT_LINKAGE}" "static" STATIC_CRT)
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -DVN_SDK_EXECUTABLES=OFF
    -DVN_SDK_SAMPLE_SOURCE=OFF
    -DVN_SDK_UNIT_TESTS=OFF
    -DVN_SDK_TRACING=OFF
    -DVN_SDK_METRICS=OFF
    -DVN_SDK_SYSTEM_INSTALL=ON
    "-DPython3_EXECUTABLE=${PYTHON3}"
    -DVN_MSVC_RUNTIME_STATIC=${STATIC_CRT}
)
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE.md" "${SOURCE_PATH}/COPYING")
