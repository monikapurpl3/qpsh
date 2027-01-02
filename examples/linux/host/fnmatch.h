#ifndef HOST_FNMATCH_H
#define HOST_FNMATCH_H
#define FNM_NOMATCH 1

/* * ? [a-z] [!a-z] and \c */
static inline int fnmatch(const char *p, const char *s, int flags)
{
	for (; *p; p++, s++) {
		if (*p == '*') {
			do {
				if (!fnmatch(p + 1, s, flags))
					return 0;
			} while (*s++);
			return FNM_NOMATCH;
		}
		if (!*s)
			return FNM_NOMATCH;
		if (*p == '[') {
			int not = p[1] == '!' || p[1] == '^', found = 0;
			const char *q = p + 1 + not;

			do {
				if (!*q)
					return FNM_NOMATCH;
				if (q[1] == '-' && q[2] && q[2] != ']') {
					found |= *q <= *s && *s <= q[2];
					q += 2;
				} else {
					found |= *q == *s;
				}
			} while (*++q != ']');
			if (found == not)
				return FNM_NOMATCH;
			p = q;
		} else if (*p != '?') {
			if (*p == '\\' && p[1])
				p++;
			if (*p != *s)
				return FNM_NOMATCH;
		}
	}
	return *s ? FNM_NOMATCH : 0;
}
#endif
