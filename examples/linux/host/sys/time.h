#ifndef HOST_SYS_TIME_H
#define HOST_SYS_TIME_H
#include <time.h>

struct timeval {
	long tv_sec;
	long tv_usec;
};

static inline int gettimeofday(struct timeval *tv, void *zone)
{
	struct timespec now;

	(void)zone;
	timespec_get(&now, TIME_UTC);
	tv->tv_sec = (long)now.tv_sec;
	tv->tv_usec = now.tv_nsec / 1000;
	return 0;
}
#endif
