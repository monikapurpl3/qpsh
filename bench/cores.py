"""For the benchmarks: keep them on the processor's fast cores.

A processor with two kinds of cores runs the same program at half the speed on the
slow ones, and Windows moves what isn't in the foreground there and back as it likes.
What this process starts inherits the choice."""
import ctypes


def fast():
    """The logical processors of the fastest kind, as a mask (0: there is one kind)."""
    k = ctypes.windll.kernel32
    need = ctypes.c_ulong()
    k.GetSystemCpuSetInformation(None, 0, ctypes.byref(need), None, 0)
    buf = ctypes.create_string_buffer(need.value)
    if not k.GetSystemCpuSetInformation(buf, need, ctypes.byref(need), None, 0):
        return 0
    kinds, at = {}, 0
    while at < need.value:
        size = int.from_bytes(buf[at:at + 4], 'little')
        group, index, kind = int.from_bytes(buf[at + 12:at + 14], 'little'), buf[at + 14][0], buf[at + 18][0]
        if group == 0:
            kinds[kind] = kinds.get(kind, 0) | 1 << index
        at += size
    return kinds[max(kinds)] if len(kinds) > 1 else 0


def keep(mask=None):
    """Stay on them from now on; how many there are, 0 if nothing was changed."""
    mask = fast() if mask is None else mask
    k = ctypes.windll.kernel32
    k.GetCurrentProcess.restype = ctypes.c_void_p
    k.SetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    return mask.bit_count() if mask and k.SetProcessAffinityMask(k.GetCurrentProcess(), mask) else 0


if __name__ == '__main__':
    import subprocess, sys
    if len(sys.argv) < 2:
        print(f'fast processors: {fast():#x}')
    else:
        keep()
        sys.exit(subprocess.run(sys.argv[1:]).returncode)
