"""How make -j scales, in qpsh and in MSYS2.

    python -I bench/jobs.py --qpsh EXE --msys C:/msys64 --work DIR [--ffmpeg SRC]
         [--gcc FOLDERS] [--jobs 1,2,4,8,16,32] [--reps 2] [--together 0] [--out FILE.json]

Two builds: 2,000 recipes that are only shell work (sed, a test, a redirection),
and, with --ffmpeg, three of FFmpeg's libraries (libavutil, libswscale,
libswresample) with gcc and nasm from --gcc (folders, with ; between them). Each
from clean. The table has seconds, and how many times faster than one job.

--together N runs both shells at the same moment for up to N jobs, which saves
time. Each gets the same half of the processor: half of its fast cores and half of its slow
ones. It is only fair while the jobs fit on the fast cores of a half. --check-together
measures that: each job count alone and side by side, and the difference.
"""
import argparse, ctypes, json, os, struct, subprocess, threading, time

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('--qpsh', required=True)
a.add_argument('--msys', required=True)
a.add_argument('--work', required=True)
a.add_argument('--ffmpeg')
a.add_argument('--gcc')
a.add_argument('--jobs', default='1,2,4,8,16,32')
a.add_argument('--reps', type=int, default=2)
a.add_argument('--together', type=int, default=0)
a.add_argument('--check-together', action='store_true')
a.add_argument('--only', default='')
a.add_argument('--out')
a = a.parse_args()
work = os.path.abspath(a.work).replace('\\', '/')
system = 'C:\\Windows\\System32;C:\\Windows'
gcc = ''.join(os.path.abspath(p) + ';' for p in (a.gcc or '').split(';') if p)
base = {k: v for k, v in os.environ.items() if k.upper() not in ('PATH', 'BASH_ENV', 'ENV', 'MAKEFLAGS')}
shells = {
    'MSYS2': ([a.msys + '/usr/bin/bash.exe', '--noprofile', '--norc', '-c'], dict(base, PATH=gcc + os.path.abspath(a.msys + '/usr/bin') + ';' + system, MSYSTEM='MINGW64')),
    'qpsh': ([os.path.abspath(a.qpsh), '-c'], dict(base, PATH=gcc + system)),
}


def halves():
    """Two masks of logical processors with the same number of cores of each kind."""
    k, n = ctypes.windll.kernel32, ctypes.c_ulong()
    k.GetLogicalProcessorInformationEx(0, None, ctypes.byref(n))
    b = ctypes.create_string_buffer(n.value)
    assert k.GetLogicalProcessorInformationEx(0, b, ctypes.byref(n))
    kinds, at = {}, 0
    while at < n.value:  # one record for each core: its class, and its mask
        kinds.setdefault(b.raw[at + 9], []).append(struct.unpack_from('Q', b.raw, at + 32)[0])
        at += struct.unpack_from('I', b.raw, at + 4)[0]
    return [sum(sum(c[len(c) // 2 * i:len(c) // 2 * (i + 1)]) for c in kinds.values()) for i in (0, 1)]


def pin(p, sh):
    """What the shell starts later is pinned with it."""
    assert ctypes.windll.kernel32.SetProcessAffinityMask(ctypes.c_void_p(int(p._handle)), ctypes.c_size_t(halves()[list(shells).index(sh)]))


def together(folder, clean, make):
    """Seconds of each shell with both started at the same moment. The one that ends first
    starts again until the other is done, so that neither has the PC for itself; that run is cut short."""
    for sh in shells:
        run(sh, f'{work}/{folder}-{sh}', clean)
    first, start = {}, threading.Barrier(len(shells))

    def one(sh):
        d = f'{work}/{folder}-{sh}'
        start.wait()
        first[sh] = run(sh, d, make, True)
        while len(first) < len(shells):
            run(sh, d, clean)
            p = subprocess.Popen(shells[sh][0] + [make], cwd=d, env=shells[sh][1], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            pin(p, sh)
            while p.poll() is None and len(first) < len(shells):
                time.sleep(.05)
            if p.poll() is None:
                subprocess.run(['taskkill', '/T', '/F', '/PID', str(p.pid)], capture_output=True)
                p.wait()
    threads = [threading.Thread(target=one, args=(sh,)) for sh in shells]
    [t.start() for t in threads]
    [t.join() for t in threads]
    return first


def run(sh, folder, code, half=False):
    t = time.perf_counter()
    p = subprocess.Popen(shells[sh][0] + [code], cwd=folder, env=shells[sh][1], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    if half:
        pin(p, sh)
    err = p.communicate()[1]
    if p.returncode:
        print(f'{sh}: {code}: status {p.returncode}\n{err.decode(errors="replace")[-1500:]}', flush=True)
        os._exit(1)
    return time.perf_counter() - t


builds = {'2,000 shell recipes': ('small', 'rm -rf o; mkdir o', 'make')}
for sh in shells:
    d = f'{work}/small-{sh}'
    os.makedirs(d, exist_ok=True)
    with open(d + '/Makefile', 'w', newline='\n') as f:
        f.write('''objs := $(foreach i,0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19,$(addprefix o/$(i)_,$(shell seq 100)))
all: $(objs)
$(objs): Makefile
\t@if test -f $@; then rm $@; fi; sed -n 's/all/$(notdir $@)/p' $< > $@.tmp && mv $@.tmp $@
''')
if a.ffmpeg:
    source = os.path.abspath(a.ffmpeg).replace('\\', '/')
    for sh in shells:
        d = f'{work}/ffmpeg-{sh}'
        if not os.path.exists(d + '/config.h'):
            os.makedirs(d, exist_ok=True)
            print(f'{sh}: configure {run(sh, d, source + "/configure --disable-doc --disable-programs --disable-autodetect"):.0f} s', flush=True)
    builds['FFmpeg: 3 libraries'] = ('ffmpeg', 'make clean', 'make libavutil/libavutil.a libswscale/libswscale.a libswresample/libswresample.a')

found, side = {}, {}
for name, (folder, clean, make) in builds.items():
    if a.only and a.only not in name:
        continue
    for j in map(int, a.jobs.split(',')):
        both = a.check_together or j <= a.together
        alone = a.check_together or not both
        for _ in range(a.reps if j > 2 else 1):
            if alone:
                for sh in shells:
                    run(sh, f'{work}/{folder}-{sh}', clean)
                    t = run(sh, f'{work}/{folder}-{sh}', f'{make} -j{j}')
                    row = found.setdefault(name, {}).setdefault(sh, {})
                    row[j] = min(t, row.get(j, 1e9))
            if both:
                for sh, t in together(folder, clean, f'{make} -j{j}').items():
                    row = (side if alone else found).setdefault(name, {}).setdefault(sh, {})
                    row[j] = min(t, row.get(j, 1e9))
        print(f'{name} -j{j}: ' + ', '.join(f'{sh} {found[name][sh][j]:.2f} s' + (f' (side by side {side[name][sh][j]:.2f} s, {side[name][sh][j] / found[name][sh][j] - 1:+.0%})' if a.check_together else '') for sh in shells), flush=True)
        if a.out:
            json.dump({'alone': found, 'side by side': side}, open(a.out, 'w'), indent=1)

for name, row in found.items():
    jobs = list(row['qpsh'])
    print(f'\n| {name} | ' + ' | '.join(f'-j{j}' for j in jobs) + ' |\n|---|' + '---:|' * len(jobs))
    for sh, t in row.items():
        print(f'| {sh} | ' + ' | '.join(f'{t[j]:.1f} s ({t[jobs[0]] / t[j]:.1f}×)' for j in jobs) + ' |')
    print('| qpsh is | ' + ' | '.join(f"{row['MSYS2'][j] / row['qpsh'][j]:.1f}× faster" for j in jobs) + ' |')
