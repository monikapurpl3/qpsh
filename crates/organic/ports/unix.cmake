# For projects that only come with Unix build files: a library from a list
# of sources, with its headers and its pkg-config file. organic puts a copy
# in every port that has a CMakeLists.txt.

# organic_library(NAME VERSION v DESCRIPTION text SOURCES ...
#   [INCLUDES dir...] [DEFINES ...] [LIBS ...] [REQUIRES pc-module...]
#   [HEADERS file...] [HEADER_DIR dir] [CFLAGS ...]
#   [SYMBOLS file])     what the DLL exports, one name per line
# GCC 15 reads C as C23 unless told, and so do newer Clangs one day.
set(CMAKE_C_STANDARD 11)

function(organic_library name)
  cmake_parse_arguments(PARSE_ARGV 1 A "" "VERSION;DESCRIPTION;HEADER_DIR;SYMBOLS" "SOURCES;INCLUDES;DEFINES;LIBS;REQUIRES;HEADERS;CFLAGS")
  set(def "")
  if(A_SYMBOLS AND BUILD_SHARED_LIBS)
    file(READ "${A_SYMBOLS}" names)
    string(REGEX REPLACE "EXPORTS|[; \t\r]" "" names "${names}")
    string(REGEX REPLACE "\n+" "\n  " names "${names}")
    set(def "${CMAKE_CURRENT_BINARY_DIR}/${name}.def")
    file(WRITE "${def}" "EXPORTS\n  ${names}\n")
  endif()
  add_library(${name} ${A_SOURCES} ${def})
  if(NOT def)
    set_target_properties(${name} PROPERTIES WINDOWS_EXPORT_ALL_SYMBOLS ON)
  endif()
  target_include_directories(${name} PRIVATE ${A_INCLUDES})
  if(MSVC)
    # The little of Unix's headers that such projects use.
    set(unix "${CMAKE_CURRENT_BINARY_DIR}/unix")
    file(WRITE "${unix}/unix.h" [=[#pragma once
#include <basetsd.h>
#include <io.h>
#include <process.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
typedef SSIZE_T ssize_t;
typedef int mode_t;
#define SSIZE_MAX INTPTR_MAX
#define S_IRUSR 0400
#define S_IWUSR 0200
#define S_IRGRP 0
#define S_IWGRP 0
#define S_IROTH 0
#define S_IWOTH 0
#define S_ISREG(m) (((m) & _S_IFMT) == _S_IFREG)
#define strcasecmp _stricmp
#define strncasecmp _strnicmp
static __inline struct tm *gmtime_r(const time_t *t, struct tm *tm)
{
  return gmtime_s(tm, t) ? NULL : tm;
}
static __inline struct tm *localtime_r(const time_t *t, struct tm *tm)
{
  return localtime_s(tm, t) ? NULL : tm;
}
static __inline int vasprintf(char **out, const char *format, va_list args)
{
  va_list again;
  int n;
  va_copy(again, args);
  n = _vscprintf(format, again);
  va_end(again);
  *out = n < 0 ? NULL : (char *) malloc((size_t) n + 1);
  return *out ? vsnprintf(*out, (size_t) n + 1, format, args) : -1;
}
static __inline int asprintf(char **out, const char *format, ...)
{
  va_list args;
  int n;
  va_start(args, format);
  n = vasprintf(out, format, args);
  va_end(args);
  return n;
}
]=])
    file(WRITE "${unix}/unistd.h" "")
    file(WRITE "${unix}/strings.h" "")
    file(WRITE "${unix}/sys/time.h" [=[#pragma once
#pragma push_macro("warning")
#undef warning
#include <winsock2.h>
#pragma pop_macro("warning")
#include <time.h>
static __inline int gettimeofday(struct timeval *tv, void *zone)
{
  struct timespec t;
  (void) zone;
  timespec_get(&t, TIME_UTC);
  tv->tv_sec = (long) t.tv_sec;
  tv->tv_usec = t.tv_nsec / 1000;
  return 0;
}
]=])
    # Locks over Windows' own. pthreads4w would do, but its pthread.h ends up
    # in front of MinGW's when gcc uses the library, and they don't match.
    file(WRITE "${unix}/pthread.h" [=[#pragma once
#pragma push_macro("warning")
#undef warning
#include <winsock2.h>
#pragma pop_macro("warning")
typedef SRWLOCK pthread_mutex_t;
typedef INIT_ONCE pthread_once_t;
#define PTHREAD_MUTEX_INITIALIZER SRWLOCK_INIT
#define PTHREAD_ONCE_INIT INIT_ONCE_STATIC_INIT
static __inline int pthread_mutex_init(pthread_mutex_t *m, const void *attr)
{
  (void) attr;
  InitializeSRWLock(m);
  return 0;
}
static __inline int pthread_mutex_destroy(pthread_mutex_t *m)
{
  (void) m;
  return 0;
}
static __inline int pthread_mutex_lock(pthread_mutex_t *m)
{
  AcquireSRWLockExclusive(m);
  return 0;
}
static __inline int pthread_mutex_trylock(pthread_mutex_t *m)
{
  return TryAcquireSRWLockExclusive(m) ? 0 : 16; /* EBUSY */
}
static __inline int pthread_mutex_unlock(pthread_mutex_t *m)
{
  ReleaseSRWLockExclusive(m);
  return 0;
}
static __inline int pthread_once(pthread_once_t *once, void (*f)(void))
{
  BOOL first;
  if (InitOnceBeginInitialize(once, 0, &first, NULL) && first) {
    f();
    InitOnceComplete(once, 0, NULL);
  }
  return 0;
}
#define pthread_testcancel() ((void) 0)
]=])
    target_include_directories(${name} PRIVATE "${unix}")
    target_compile_options(${name} PRIVATE $<$<COMPILE_LANGUAGE:C>:/FIunix.h>)
  endif()
  if(MINGW)
    # asprintf and such.
    target_compile_definitions(${name} PRIVATE _GNU_SOURCE)
  endif()
  target_compile_definitions(${name} PRIVATE ${A_DEFINES} _CRT_SECURE_NO_WARNINGS _CRT_NONSTDC_NO_WARNINGS)
  target_link_libraries(${name} PRIVATE ${A_LIBS})
  install(TARGETS ${name} RUNTIME DESTINATION bin LIBRARY DESTINATION lib ARCHIVE DESTINATION lib)
  install(FILES ${A_HEADERS} DESTINATION "include/${A_HEADER_DIR}")
  set(private "")
  foreach(l IN LISTS A_LIBS)
    if(NOT l MATCHES "::")
      string(APPEND private " -l${l}")
    endif()
  endforeach()
  list(JOIN A_REQUIRES " " requires)
  list(JOIN A_CFLAGS " " cflags)
  file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/${name}.pc" "prefix=${CMAKE_INSTALL_PREFIX}
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: ${name}
Description: ${A_DESCRIPTION}
Version: ${A_VERSION}
Requires.private: ${requires}
Libs: -L\${libdir} -l${name}
Libs.private:${private}
Cflags: -I\${includedir} ${cflags}
")
  install(FILES "${CMAKE_CURRENT_BINARY_DIR}/${name}.pc" DESTINATION lib/pkgconfig)
endfunction()
