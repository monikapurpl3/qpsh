
/* The functions of files.h: a FILE of this DLL's own on the same open
 * file, which stands after them where it would have. */
#include <windows.h>
#include <io.h>

static FILE *vs_open(void *h, const char *mode)
{
  HANDLE own;
  int fd;
  FILE *f;
  if (!DuplicateHandle(GetCurrentProcess(), h, GetCurrentProcess(), &own, 0, FALSE, DUPLICATE_SAME_ACCESS))
    return NULL;
  fd = _open_osfhandle((intptr_t) own, 0);
  if (fd < 0) {
    CloseHandle(own);
    return NULL;
  }
  f = _fdopen(fd, mode);
  if (!f)
    _close(fd);
  return f;
}

static void vs_close_read(void *h, FILE *f)
{
  LARGE_INTEGER at;
  at.QuadPart = _ftelli64(f);
  fclose(f);
  if (at.QuadPart >= 0)
    SetFilePointerEx(h, at, NULL, FILE_BEGIN);
}

#define VS_READS(type, name, params, call, failed) \
  type name params \
  { \
    FILE *f = vs_open(h, "rb"); \
    type r = failed; \
    if (f) { \
      r = call; \
      vs_close_read(h, f); \
    } \
    return r; \
  }
#define VS_WRITES(name, params, call) \
  int name params \
  { \
    FILE *f = vs_open(h, "wb"); \
    int r = VS_ERROR; \
    if (f) { \
      r = call; \
      if (fclose(f)) \
        r = VS_ERROR; \
    } \
    return r; \
  }

VS_READS(int, vsGuessSerializationModeH, (void *h), vsGuessSerializationMode(f), ASCII_SERIALIZATION_MODE)
VS_WRITES(vsStoreLocalmotionsH, (void *h, const LocalMotions* lms, const int mode), vsStoreLocalmotions(f, lms, mode))
VS_READS(int, vsReadFileVersionH, (void *h, const int mode), vsReadFileVersion(f, mode), VS_ERROR)
VS_READS(int, vsReadFromFileH, (void *h, LocalMotions* lms, const int mode), vsReadFromFile(f, lms, mode), VS_ERROR)
VS_READS(int, vsReadLocalMotionsFileH, (void *h, VSManyLocalMotions* lms), vsReadLocalMotionsFile(f, lms), VS_ERROR)
VS_READS(int, vsReadOldTransformsH, (const VSTransformData* td, void *h, VSTransformations* trans), vsReadOldTransforms(td, f, trans), VS_ERROR)
VS_WRITES(vsPrepareFileH, (const VSMotionDetect* td, void *h), vsPrepareFile(td, f))
VS_WRITES(vsWriteToFileH, (const VSMotionDetect* td, void *h, const LocalMotions* lms), vsWriteToFile(td, f, lms))

LocalMotions vsRestoreLocalmotionsH(void *h, const int mode)
{
  LocalMotions r;
  FILE *f = vs_open(h, "rb");
  vs_vector_init(&r, 0);
  if (f) {
    r = vsRestoreLocalmotions(f, mode);
    vs_close_read(h, f);
  }
  return r;
}
