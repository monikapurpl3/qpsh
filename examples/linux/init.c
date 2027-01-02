/* The first program of a Linux that has nothing else: it says hello and restarts the
 * computer, which ends QEMU. No C library, only the kernel's own calls. */
static long call(long number, long a, long b, long c, long d)
{
	long result;

	__asm__ volatile("int $0x80" : "=a"(result) : "a"(number), "b"(a), "c"(b), "d"(c), "S"(d) : "memory");
	return result;
}

static void say(const char *text)
{
	long length = 0;

	while (text[length])
		length++;
	call(4, 1, (long)text, length, 0); /* write */
}

void _start(void)
{
	static char uname[6][65];

	call(122, (long)uname, 0, 0, 0);
	say("\nHello from ");
	for (int i = 0; i < 5; i++) {
		say(uname[i]);
		say(" ");
	}
	say("\n");
	call(88, 0xfee1dead, 672274793, 0x01234567, 0); /* reboot */
	for (;;)
		;
}
