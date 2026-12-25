# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_gitlab(
  GITLAB_URL https://code.videolan.org
  OUT_SOURCE_PATH SOURCE_PATH
  REPO videolan/libplacebo
  REF v7.387.0
  SHA512 57db9dd1526345dd95033fb4ae0db0ae8ae311973a3159307b67fd5504dad7810ed406f76c8ab7e952f7556e598cccaeb4abe6d2f5f623a73ed63418442337ae
)
# Python modules for its code generator (git submodules, not in the archive).
vcpkg_from_github(
  OUT_SOURCE_PATH JINJA
  REPO pallets/jinja
  REF 15206881c006c79667fe5154fe80c01c65410679
  SHA512 e1082222a4660e60f05e970e7c5b6f2fab377ba01c273bcb6fe0ead457ea5d4764c1d95fb3264b6bc371e122d574517ac35b6ae3858b50bc4918acd08a3f75de
)
vcpkg_from_github(
  OUT_SOURCE_PATH MARKUPSAFE
  REPO pallets/markupsafe
  REF 297fc8e356e6836a62087949245d09a28e9f1b13
  SHA512 8e16146b42de9f0939b706c1652d4c5fe8e67e1f7e0c5a0e37d698d9ab10dcadf3e26b12e4be2b37209c33703996351b02c54af7ceb2d9eaf24aede7cecdf648
)
file(REMOVE_RECURSE "${SOURCE_PATH}/3rdparty/jinja" "${SOURCE_PATH}/3rdparty/markupsafe")
file(COPY "${JINJA}/" DESTINATION "${SOURCE_PATH}/3rdparty/jinja")
file(COPY "${MARKUPSAFE}/" DESTINATION "${SOURCE_PATH}/3rdparty/markupsafe")
# Vulkan from the graphics driver when a program asks for it. Linking to its
# DLL would keep programs from starting on a PC that has none.
vcpkg_replace_string("${SOURCE_PATH}/src/vulkan/context.c" "#ifdef PL_HAVE_VK_PROC_ADDR
VKAPI_ATTR" "#ifdef _WIN32
#include <windows.h>
#endif

#ifdef PL_HAVE_VK_PROC_ADDR
VKAPI_ATTR")
vcpkg_replace_string("${SOURCE_PATH}/src/vulkan/context.c" "    return vkGetInstanceProcAddr;
#else" "    return vkGetInstanceProcAddr;
#else
#ifdef _WIN32
    HMODULE dll = LoadLibraryExA(\"vulkan-1.dll\", NULL, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    if (dll)
        return (PFN_vkGetInstanceProcAddr) (void *) GetProcAddress(dll, \"vkGetInstanceProcAddr\");
#endif")
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # The source is GNU C, which cl.exe can't compile and clang-cl can.
  find_program(CLANG_CL clang-cl PATHS
    "$ENV{ProgramW6432}/LLVM/bin" "$ENV{ProgramFiles}/LLVM/bin"
    "${VCPKG_VISUAL_STUDIO_PATH}/VC/Tools/Llvm/x64/bin" "$ENV{VCINSTALLDIR}/Tools/Llvm/x64/bin")
  if(NOT CLANG_CL)
    message(FATAL_ERROR "libplacebo needs clang-cl. Install LLVM (winget install LLVM.LLVM), or Visual Studio's \"C++ Clang tools\".")
  endif()
  # Meson looks for lld-link by its name.
  get_filename_component(CLANG_DIR "${CLANG_CL}" DIRECTORY)
  vcpkg_add_to_path("${CLANG_DIR}")
  list(APPEND VCPKG_CMAKE_CONFIGURE_OPTIONS "-DCMAKE_C_COMPILER=${CLANG_CL}" "-DCMAKE_CXX_COMPILER=${CLANG_CL}")
endif()
vcpkg_configure_meson(
  SOURCE_PATH "${SOURCE_PATH}"
  OPTIONS
    -Dvulkan=enabled
    -Dvk-proc-addr=disabled
    "-Dvulkan-registry=${CURRENT_INSTALLED_DIR}/share/vulkan/registry/vk.xml"
    -Dshaderc=enabled
    -Dglslang=disabled
    -Dlcms=enabled
    -Dopengl=disabled
    -Dd3d11=disabled
    -Dlibdovi=disabled
    -Dunwind=disabled
    -Dxxhash=disabled
    -Ddemos=false
    -Dtests=false
)
vcpkg_install_meson()
vcpkg_fixup_pkgconfig()
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # -lNAME is NAME.lib to MSVC's linker.
  foreach(d lib debug/lib)
    if(EXISTS "${CURRENT_PACKAGES_DIR}/${d}/libplacebo.lib")
      file(RENAME "${CURRENT_PACKAGES_DIR}/${d}/libplacebo.lib" "${CURRENT_PACKAGES_DIR}/${d}/placebo.lib")
    endif()
  endforeach()
endif()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE")
