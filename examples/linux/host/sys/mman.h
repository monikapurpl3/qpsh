#ifndef HOST_SYS_MMAN_H
#define HOST_SYS_MMAN_H
#include <errno.h>
#include <io.h>
#include <stddef.h>

#define PROT_READ 1
#define PROT_WRITE 2
#define MAP_SHARED 1
#define MAP_PRIVATE 2
#define MAP_FAILED ((void *)-1)

/* (Not windows.h: it has names that the tools have as well.) */
__declspec(dllimport) void *__stdcall CreateFileMappingW(void *file, void *security, unsigned long protect, unsigned long high, unsigned long low, const wchar_t *name);
__declspec(dllimport) void *__stdcall MapViewOfFile(void *mapping, unsigned long access, unsigned long high, unsigned long low, size_t size);
__declspec(dllimport) int __stdcall UnmapViewOfFile(const void *address);
__declspec(dllimport) int __stdcall CloseHandle(void *handle);

static inline void *mmap(void *address, size_t size, int protect, int flags, int fd, long long offset)
{
	int write = (protect & PROT_WRITE) && (flags & MAP_SHARED);
	void *mapping, *view;

	(void)address;
	/* PAGE_READWRITE for changes to the file, else PAGE_WRITECOPY */
	mapping = CreateFileMappingW((void *)_get_osfhandle(fd), NULL, write ? 4 : 8, 0, 0, NULL);
	if (!mapping) {
		errno = EACCES;
		return MAP_FAILED;
	}
	/* FILE_MAP_WRITE or FILE_MAP_COPY */
	view = MapViewOfFile(mapping, write ? 2 : 1, (unsigned long)(offset >> 32), (unsigned long)offset, size);
	CloseHandle(mapping);
	if (!view) {
		errno = ENOMEM;
		return MAP_FAILED;
	}
	return view;
}

static inline int munmap(void *address, size_t size)
{
	(void)size;
	return UnmapViewOfFile(address) ? 0 : -1;
}
#endif
