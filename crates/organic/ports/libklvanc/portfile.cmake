# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO stoth68000/libklvanc
  REF vid.obe.1.7.0
  SHA512 da40611c60045fa6073d7844e2fbd65338703b3811da0c2ae9c1830302da69524b98e838abb8a82068aba502754ac7657f7b813441054a2b7ad8ce007e0d0bed
)
# The standard name, which MSVC has too.
foreach(f core-private.h libklvanc/vanc.h libklvanc/vanc-lines.h libklvanc/vanc-packets.h)
  vcpkg_replace_string("${SOURCE_PATH}/src/${f}" "<sys/errno.h>" "<errno.h>")
endforeach()
foreach(f klbitstream_readwriter.h libklvanc/klrestricted_code_path.h)
  vcpkg_replace_string("${SOURCE_PATH}/src/${f}" "__inline__" "__inline")
endforeach()
vcpkg_replace_string("${SOURCE_PATH}/src/libklvanc/vanc-eia_708b.h" ";;" ";")
# This header is installed, and so has to do without sys/time.h itself.
vcpkg_replace_string("${SOURCE_PATH}/src/libklvanc/klrestricted_code_path.h" "#include <sys/time.h>" "#ifdef _MSC_VER
#include <winsock2.h>
#include <time.h>
static __inline int klrcp_gettimeofday(struct timeval *tv, void *zone)
{
	struct timespec t;
	(void)zone;
	timespec_get(&t, TIME_UTC);
	tv->tv_sec = (long)t.tv_sec;
	tv->tv_usec = t.tv_nsec / 1000;
	return 0;
}
#define gettimeofday klrcp_gettimeofday
#else
#include <sys/time.h>
#endif")
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # The mutex is one of Windows' (unix.cmake), whoever uses the header.
  vcpkg_replace_string("${SOURCE_PATH}/src/libklvanc/cache.h" "#include <pthread.h>" "#ifdef KLVANC_BUILD
#include <pthread.h>
typedef pthread_mutex_t klvanc_mutex;
#else
typedef void *klvanc_mutex; /* SRWLOCK */
#endif")
  vcpkg_replace_string("${SOURCE_PATH}/src/libklvanc/cache.h" "pthread_mutex_t mutex;" "klvanc_mutex mutex;")
endif()
file(COPY "${CMAKE_CURRENT_LIST_DIR}/CMakeLists.txt" "${CMAKE_CURRENT_LIST_DIR}/unix.cmake" DESTINATION "${SOURCE_PATH}")
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
vcpkg_fixup_pkgconfig()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/lgpl-2.1.txt")
