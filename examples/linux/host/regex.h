/* POSIX extended regular expressions, as many as the kernel's tools use: a | b, (...),
 * [...], . * + ? ^ $ and \c. The first match, not always the longest. */
#ifndef HOST_REGEX_H
#define HOST_REGEX_H
#include <ctype.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define REG_EXTENDED 1
#define REG_ICASE 2
#define REG_NOSUB 4
#define REG_NOMATCH 1
#define REG_BADPAT 2

typedef struct { char *pattern; int flags; size_t re_nsub; } regex_t;
typedef struct { long rm_so, rm_eo; } regmatch_t;

/* What has to match after the piece at hand. */
struct host_re_next {
	const char *alternatives, *end;
	const struct host_re_next *up;
};

/* The end of the (...) or [...] or character at p; NULL if it has none. */
static inline const char *host_re_atom(const char *p, const char *end)
{
	if (*p == '\\')
		return p + 1 < end ? p + 2 : NULL;
	if (*p == '[') {
		p += p[1] == '^' ? 2 : 1;
		if (p < end && *p == ']')
			p++;
		while (p < end && *p != ']')
			p++;
		return p < end ? p + 1 : NULL;
	}
	if (*p == '(') {
		for (p++; p && p < end && *p != ')';)
			p = host_re_atom(p, end);
		return p && p < end ? p + 1 : NULL;
	}
	return p + 1;
}

static inline int host_re_char(const char *p, const char *end, int c, int flags)
{
	int not = 0, found = 0;
	#define HOST_RE_CASE(x) ((flags & REG_ICASE) ? tolower((unsigned char)(x)) : (unsigned char)(x))

	if (!c)
		return 0;
	if (*p == '.')
		return 1;
	c = HOST_RE_CASE(c);
	if (*p == '\\')
		return HOST_RE_CASE(p[1]) == c;
	if (*p != '[')
		return HOST_RE_CASE(*p) == c;
	if (*++p == '^') {
		not = 1;
		p++;
	}
	for (end--; p < end; p++) {
		if (p + 2 < end && p[1] == '-') {
			found |= HOST_RE_CASE(*p) <= c && c <= HOST_RE_CASE(p[2]);
			p += 2;
		} else {
			found |= HOST_RE_CASE(*p) == c;
		}
	}
	return found != not;
}

static const char *host_re_any(const char *p, const char *end, const char *s, const char *start, int flags, const struct host_re_next *next);

/* One alternative from p on: where the match ends, or NULL. */
static inline const char *host_re_here(const char *p, const char *end, const char *s, const char *start, int flags, const struct host_re_next *next)
{
	const char *after, *r;
	int min = 1, many = 0;

	if (p == end || *p == '|')
		return next ? host_re_here(next->alternatives, next->end, s, start, flags, next->up) : s;
	if (*p == '^')
		return s == start ? host_re_here(p + 1, end, s, start, flags, next) : NULL;
	if (*p == '$')
		return !*s ? host_re_here(p + 1, end, s, start, flags, next) : NULL;
	after = host_re_atom(p, end);
	if (after < end && strchr("*+?", *after)) {
		min = *after == '+';
		many = *after != '?';
		after++;
	}
	if (*p == '(') {
		const char *close = host_re_atom(p, end) - 1;
		/* once more, or what comes after the group */
		struct host_re_next rest = { after, end, next }, again = { p, end, next };

		r = host_re_any(p + 1, close, s, start, flags, &rest);
		if (!r && many && *s) {
			const char *one = host_re_any(p + 1, close, s, start, flags, NULL);

			if (one && one > s)
				r = host_re_here(again.alternatives, again.end, one, start, flags, again.up);
		}
		return r || min ? r : host_re_here(after, end, s, start, flags, next);
	}
	if (host_re_char(p, host_re_atom(p, end), (unsigned char)*s, flags)) {
		const char *t = s + 1;

		if (many)
			while (host_re_char(p, host_re_atom(p, end), (unsigned char)*t, flags))
				t++;
		for (; t > s; t--) {
			r = host_re_here(after, end, t, start, flags, next);
			if (r)
				return r;
		}
	}
	return min ? NULL : host_re_here(after, end, s, start, flags, next);
}

static inline const char *host_re_any(const char *p, const char *end, const char *s, const char *start, int flags, const struct host_re_next *next)
{
	for (;;) {
		const char *r = host_re_here(p, end, s, start, flags, next);

		if (r)
			return r;
		while (p < end && *p != '|')
			p = host_re_atom(p, end);
		if (p == end)
			return NULL;
		p++;
	}
}

static inline int regcomp(regex_t *re, const char *pattern, int flags)
{
	const char *p = pattern, *end = p + strlen(p);

	while (p && p < end)
		p = *p == ')' ? NULL : host_re_atom(p, end);
	re->pattern = p ? _strdup(pattern) : NULL;
	re->flags = flags;
	re->re_nsub = 0;
	return re->pattern ? 0 : REG_BADPAT;
}

static inline int regexec(const regex_t *re, const char *s, size_t n, regmatch_t *match, int flags)
{
	const char *at = s, *end;

	(void)flags;
	for (;; at++) {
		end = host_re_any(re->pattern, re->pattern + strlen(re->pattern), at, s, re->flags, NULL);
		if (end)
			break;
		if (!*at)
			return REG_NOMATCH;
	}
	if (n && !(re->flags & REG_NOSUB)) {
		match[0].rm_so = (long)(at - s);
		match[0].rm_eo = (long)(end - s);
	}
	return 0;
}

static inline size_t regerror(int code, const regex_t *re, char *text, size_t size)
{
	(void)code;
	(void)re;
	return snprintf(text, size, "bad regular expression") + 1;
}

static inline void regfree(regex_t *re)
{
	free(re->pattern);
}
#endif
