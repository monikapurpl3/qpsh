#ifndef HOST_GETOPT_H
#define HOST_GETOPT_H
#include <stdio.h>
#include <string.h>

#define no_argument 0
#define required_argument 1
#define optional_argument 2

struct option {
	const char *name;
	int has_arg;
	int *flag;
	int val;
};

/* One copy of them in a program, whatever number of files include this. */
__declspec(selectany) char *optarg = NULL;
__declspec(selectany) int optind = 1, opterr = 1, optopt = 0;
__declspec(selectany) int host_optpos = 1;

static inline int getopt_long(int argc, char *const argv[], const char *letters, const struct option *longs, int *index)
{
	const char *arg, *p;

	optarg = NULL;
	if (optind >= argc || argv[optind][0] != '-' || !argv[optind][1])
		return -1;
	arg = argv[optind];
	if (!strcmp(arg, "--")) {
		optind++;
		return -1;
	}
	if (longs && arg[1] == '-') {
		size_t n = strcspn(arg + 2, "=");
		int i;

		optind++;
		for (i = 0; longs[i].name; i++) {
			if (strncmp(longs[i].name, arg + 2, n) || longs[i].name[n])
				continue;
			if (arg[2 + n] == '=')
				optarg = (char *)arg + 3 + n;
			else if (longs[i].has_arg == required_argument && optind < argc)
				optarg = argv[optind++];
			if ((longs[i].has_arg == required_argument && !optarg) || (longs[i].has_arg == no_argument && optarg))
				break;
			if (index)
				*index = i;
			if (!longs[i].flag)
				return longs[i].val;
			*longs[i].flag = longs[i].val;
			return 0;
		}
		if (opterr)
			fprintf(stderr, "%s: bad option '%s'\n", argv[0], arg);
		return '?';
	}
	optopt = arg[host_optpos++];
	p = optopt == ':' ? NULL : strchr(letters, optopt);
	if (p && p[1] == ':') {
		if (arg[host_optpos])
			optarg = (char *)arg + host_optpos;
		else if (p[2] != ':' && optind + 1 < argc)
			optarg = argv[++optind];
		else if (p[2] != ':')
			p = NULL;
	}
	if (optarg || !arg[host_optpos] || !p) {
		optind++;
		host_optpos = 1;
	}
	if (!p) {
		if (opterr)
			fprintf(stderr, "%s: bad option '-%c'\n", argv[0], optopt);
		return '?';
	}
	return optopt;
}

static inline int getopt(int argc, char *const argv[], const char *letters)
{
	return getopt_long(argc, argv, letters, NULL, NULL);
}
#endif
