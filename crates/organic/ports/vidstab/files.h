
/* A FILE belongs to one C runtime. MinGW's, and cl's without /MD, aren't
 * the one this DLL uses, so files are passed as Windows' own handles. */
#include <stdio.h>
VS_API int vsGuessSerializationModeH(void *h);
VS_API int vsStoreLocalmotionsH(void *h, const LocalMotions* lms, const int serializationMode);
VS_API LocalMotions vsRestoreLocalmotionsH(void *h, const int serializationMode);
VS_API int vsPrepareFileH(const VSMotionDetect* td, void *h);
VS_API int vsWriteToFileH(const VSMotionDetect* td, void *h, const LocalMotions* lms);
VS_API int vsReadFileVersionH(void *h, const int serializationMode);
VS_API int vsReadFromFileH(void *h, LocalMotions* lms, const int serializationMode);
VS_API int vsReadLocalMotionsFileH(void *h, VSManyLocalMotions* lms);
VS_API int vsReadOldTransformsH(const VSTransformData* td, void *h, VSTransformations* trans);
#ifndef VIDSTAB_EXPORTS
#include <io.h>
static __inline void *vs_file_handle(FILE *f)
{
  fflush(f);
  return (void *) _get_osfhandle(_fileno(f));
}
#define vsGuessSerializationMode(f) vsGuessSerializationModeH(vs_file_handle(f))
#define vsStoreLocalmotions(f, lms, mode) vsStoreLocalmotionsH(vs_file_handle(f), lms, mode)
#define vsRestoreLocalmotions(f, mode) vsRestoreLocalmotionsH(vs_file_handle(f), mode)
#define vsPrepareFile(td, f) vsPrepareFileH(td, vs_file_handle(f))
#define vsWriteToFile(td, f, lms) vsWriteToFileH(td, vs_file_handle(f), lms)
#define vsReadFileVersion(f, mode) vsReadFileVersionH(vs_file_handle(f), mode)
#define vsReadFromFile(f, lms, mode) vsReadFromFileH(vs_file_handle(f), lms, mode)
#define vsReadLocalMotionsFile(f, lms) vsReadLocalMotionsFileH(vs_file_handle(f), lms)
#define vsReadOldTransforms(td, f, trans) vsReadOldTransformsH(td, vs_file_handle(f), trans)
#endif

