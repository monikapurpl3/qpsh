# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO zapping-vbi/zvbi
  REF v0.2.47
  SHA512 3375ccf04b95ae06a832fbfc90635189b5f28b6dd933a7a0d715b0cdd98aafd84c832d9a3a84b1f10892b95a0f5113c654a5f122746ce02a5f0a5ab0f1fea9ec
)
# iconv through Windows itself: GNU's takes ten minutes to build.
vcpkg_from_github(
  OUT_SOURCE_PATH ICONV
  REPO win-iconv/win-iconv
  REF v0.0.10
  SHA512 052ced96eae9a83abb90bf64d39e764f27c8e5f4eb7671a4f64ea53160331e8253d74ed94dc38dd000438dca7d97e9ad246eb9350d56f1846a4fd191141fd531
)
# To zvbi, UCS-2 is what this machine has in memory, without a mark.
vcpkg_replace_string("${ICONV}/win_iconv.c" "_stricmp(name, \"UCS-2\") == 0 || _stricmp(name, \"UCS2\") == 0 ||" "")
file(COPY "${ICONV}/win_iconv.c" "${ICONV}/iconv.h" DESTINATION "${SOURCE_PATH}/iconv")
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
# Its header, for programs built with cl.exe.
vcpkg_replace_string("${SOURCE_PATH}/src/libzvbi.h" "#include <sys/types.h> /* size_t, ssize_t */" "#include <sys/types.h>
#ifdef _MSC_VER
#  include <basetsd.h>
typedef SSIZE_T ssize_t;
#endif")
vcpkg_replace_string("${SOURCE_PATH}/src/libzvbi.h" "#include <sys/time.h> /* struct timeval */" "#ifdef _MSC_VER
#  include <winsock2.h>
#else
#  include <sys/time.h>
#endif")
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # The mutex is one of Windows' (unix.cmake), whoever uses the header.
  vcpkg_replace_string("${SOURCE_PATH}/src/libzvbi.h" "#include <pthread.h>" "")
  vcpkg_replace_string("${SOURCE_PATH}/src/libzvbi.h" "pthread_mutex_t\t\tmutex;" "void *\t\t\tmutex; /* SRWLOCK */")
endif()
if(VCPKG_LIBRARY_LINKAGE STREQUAL "dynamic")
  # cl.exe has to be told which of a DLL's names are data.
  file(READ "${SOURCE_PATH}/src/libzvbi.h" text)
  string(REGEX REPLACE "extern (const u?int8_t[ \t]+_vbi_)" "extern _VBI_DATA \\1" text "${text}")
  string(REPLACE "#include <sys/types.h>\n" "#include <sys/types.h>\n#ifdef _MSC_VER\n#  define _VBI_DATA __declspec(dllimport)\n#else\n#  define _VBI_DATA\n#endif\n" text "${text}")
  file(WRITE "${SOURCE_PATH}/src/libzvbi.h" "${text}")
endif()
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # The source is GNU C, which cl.exe can't compile and clang-cl can.
  find_program(CLANG_CL clang-cl PATHS
    "$ENV{ProgramW6432}/LLVM/bin" "$ENV{ProgramFiles}/LLVM/bin"
    "${VCPKG_VISUAL_STUDIO_PATH}/VC/Tools/Llvm/x64/bin" "$ENV{VCINSTALLDIR}/Tools/Llvm/x64/bin")
  if(NOT CLANG_CL)
    message(FATAL_ERROR "zvbi needs clang-cl. Install LLVM (winget install LLVM.LLVM), or Visual Studio's \"C++ Clang tools\".")
  endif()
  list(APPEND VCPKG_CMAKE_CONFIGURE_OPTIONS "-DCMAKE_C_COMPILER=${CLANG_CL}")
endif()
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/COPYING.md")
