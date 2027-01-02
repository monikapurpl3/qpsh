#ifndef HOST_PTHREAD_H
#define HOST_PTHREAD_H
#include <errno.h>
#include <process.h>
#include <stdlib.h>

typedef struct host_thread {
	void *(*run)(void *);
	void *value;
	uintptr_t handle;
} *pthread_t;
typedef void pthread_attr_t;

__declspec(selectany) __declspec(thread) struct host_thread *host_self;
__declspec(dllimport) unsigned long __stdcall WaitForSingleObject(void *handle, unsigned long ms);
__declspec(dllimport) int __stdcall CloseHandle(void *handle);

static inline unsigned __stdcall host_thread_main(void *t)
{
	host_self = t;
	host_self->value = host_self->run(host_self->value);
	return 0;
}

static inline int pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*run)(void *), void *value)
{
	struct host_thread *t = malloc(sizeof(*t));

	(void)attr;
	if (!t)
		return EAGAIN;
	t->run = run;
	t->value = value;
	t->handle = _beginthreadex(NULL, 0, host_thread_main, t, 0, NULL);
	if (!t->handle) {
		free(t);
		return EAGAIN;
	}
	*thread = t;
	return 0;
}

__attribute__((noreturn)) static inline void pthread_exit(void *value)
{
	host_self->value = value;
	_endthreadex(0);
	__builtin_unreachable();
}

static inline int pthread_join(pthread_t t, void **value)
{
	WaitForSingleObject((void *)t->handle, ~0ul);
	CloseHandle((void *)t->handle);
	if (value)
		*value = t->value;
	free(t);
	return 0;
}
#endif
