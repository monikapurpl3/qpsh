/* What the kernel's own build tools use of POSIX, on top of Windows' C runtime. */
#ifndef HOST_UNISTD_H
#define HOST_UNISTD_H
#include <direct.h>
#include <errno.h>
#include <fcntl.h>
#include <getopt.h>
#include <io.h>
#include <process.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

/* (Visual C++ has a macro of that name.) */
#undef __guarded_by

/* The kernel's own has a struct with nothing but `int : 0;`. In Microsoft's ABI that has 4
 * bytes, not 0, and ARRAY_SIZE() would be 4 too large. */
#define __BUILD_BUG_ON_ZERO_MSG(e, msg, ...) ((int)sizeof(char[1 - 2 * !!(e)]) - 1)

typedef long long ssize_t;
typedef int pid_t;
typedef unsigned int uid_t, gid_t;
#define PATH_MAX 4096
#define O_LARGEFILE 0
#define STDIN_FILENO 0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2
#define F_OK 0
#define X_OK 0
#define W_OK 2
#define R_OK 4

static inline int ftruncate(int fd, long long size)
{
	return _chsize_s(fd, size) ? -1 : 0;
}

static inline int fsync(int fd)
{
	return _commit(fd);
}

/* (Who asks for it reads and writes if it can't be had.) */
static inline ssize_t copy_file_range(int in, long long *in_at, int out, long long *out_at, size_t size, unsigned flags)
{
	(void)in, (void)in_at, (void)out, (void)out_at, (void)size, (void)flags;
	errno = ENOSYS;
	return -1;
}

__attribute__((format(printf, 2, 3), unused)) static int dprintf(int fd, const char *format, ...)
{
	char text[8192];
	va_list args;
	int n;

	va_start(args, format);
	n = vsnprintf(text, sizeof(text), format, args);
	va_end(args);
	return n < 0 || n >= (int)sizeof(text) ? -1 : _write(fd, text, n);
}

static inline char *strndup(const char *s, size_t n)
{
	size_t len = strnlen(s, n);
	char *copy = malloc(len + 1);

	if (copy) {
		memcpy(copy, s, len);
		copy[len] = 0;
	}
	return copy;
}

static inline char *strchrnul(const char *s, int c)
{
	while (*s && *s != (char)c)
		s++;
	return (char *)s;
}

static inline char *strsep(char **rest, const char *separators)
{
	char *start = *rest;

	if (start) {
		*rest += strcspn(start, separators);
		if (**rest)
			*(*rest)++ = 0;
		else
			*rest = NULL;
	}
	return start;
}

static inline ssize_t getline(char **line, size_t *size, FILE *f)
{
	size_t n = 0;
	int c;

	while ((c = fgetc(f)) != EOF) {
		if (n + 2 > *size) {
			char *more = realloc(*line, *size ? *size * 2 : 128);

			if (!more)
				return -1;
			*line = more;
			*size = *size ? *size * 2 : 128;
		}
		(*line)[n++] = (char)c;
		if (c == '\n')
			break;
	}
	if (!n)
		return -1;
	(*line)[n] = 0;
	return (ssize_t)n;
}

/* Replaces a file that is there. (Not with windows.h: it has names that the tools have as well.) */
__declspec(dllimport) int __stdcall MoveFileExA(const char *from, const char *to, unsigned long flags);

static inline int host_rename(const char *from, const char *to)
{
	if (MoveFileExA(from, to, 1))
		return 0;
	errno = EACCES;
	return -1;
}
#define rename host_rename
#define strtok_r strtok_s

/* popen(command, "r") with sh, not with cmd as _popen does it. One at a time. */
__declspec(selectany) intptr_t host_child;

static inline FILE *popen(const char *command, const char *mode)
{
	char *quoted = malloc(strlen(command) * 2 + 3), *q = quoted;
	size_t slashes = 0;
	int ends[2], out;

	(void)mode;
	if (!quoted || _pipe(ends, 65536, _O_BINARY | _O_NOINHERIT))
		return NULL;
	/* Windows has one command line: double the \ before a ", and one for the " */
	*q++ = '"';
	for (;; command++) {
		if (*command == '"' || !*command)
			for (; slashes; slashes--)
				*q++ = '\\';
		if (!*command)
			break;
		if (*command == '"')
			*q++ = '\\';
		slashes = *command == '\\' ? slashes + 1 : 0;
		*q++ = *command;
	}
	*q++ = '"';
	*q = 0;
	fflush(stdout);
	out = _dup(1);
	_dup2(ends[1], 1);
	_close(ends[1]);
	host_child = _spawnlp(_P_NOWAIT, "sh", "sh", "-c", quoted, NULL);
	_dup2(out, 1);
	_close(out);
	free(quoted);
	if (host_child == -1) {
		_close(ends[0]);
		return NULL;
	}
	return _fdopen(ends[0], "rb");
}

static inline int pclose(FILE *f)
{
	int status;

	fclose(f);
	return _cwait(&status, host_child, 0) == -1 ? -1 : status << 8;
}

/* Files have the line ends that the tools write, stdin and stdout as well. */
__attribute__((constructor, unused)) static void host_binary_files(void)
{
	_set_fmode(_O_BINARY);
	_setmode(0, _O_BINARY);
	_setmode(1, _O_BINARY);
	_setmode(2, _O_BINARY);
}
#endif
