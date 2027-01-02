#ifndef HOST_ERR_H
#define HOST_ERR_H
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define warn(...) (fprintf(stderr, __VA_ARGS__), fprintf(stderr, ": %s\n", strerror(errno)))
#define warnx(...) (fprintf(stderr, __VA_ARGS__), fputc('\n', stderr))
#define err(status, ...) (warn(__VA_ARGS__), exit(status))
#define errx(status, ...) (warnx(__VA_ARGS__), exit(status))
#endif
