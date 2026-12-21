/* Binary stdout/stderr (LF line endings) for the test helpers. */
#include <io.h>
#include <fcntl.h>
static void __cdecl set_binary(void) { _setmode(1, _O_BINARY); _setmode(2, _O_BINARY); }
#pragma section(".CRT$XCU", read)
__declspec(allocate(".CRT$XCU")) static void (__cdecl *p_set_binary)(void) = set_binary;
