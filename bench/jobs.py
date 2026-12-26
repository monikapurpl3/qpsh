"""How make -j scales, in qpsh and in MSYS2.

    python -I bench/jobs.py --qpsh EXE --msys C:/msys64 --work DIR [--ffmpeg SRC]
         [--gcc FOLDERS] [--jobs 1,2,4,8,16,32] [--reps 2] [--out FILE.json]

Two builds: 400 recipes (--recipes) that are only shell work (sed, a test, a
redirection), and, with --ffmpeg, three of FFmpeg's libraries (libavutil, libswscale,
libswresample) with gcc and nasm from --gcc (folders, with ; between them). Each
from clean, one after another; on the fast cores as long as those are enough. The table has
seconds, and how many times faster than one job.
"""
import argparse, json, os, subprocess, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cores

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('--qpsh', required=True)
a.add_argument('--msys', required=True)
a.add_argument('--work', required=True)
a.add_argument('--ffmpeg')
a.add_argument('--gcc')
a.add_argument('--jobs', default='1,2,4,8,16,32')
a.add_argument('--recipes', type=int, default=400)
a.add_argument('--reps', type=int, default=2)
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


def run(sh, folder, code):
    t = time.perf_counter()
    p = subprocess.Popen(shells[sh][0] + [code], cwd=folder, env=shells[sh][1], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    err = p.communicate()[1]
    if p.returncode:
        print(f'{sh}: {code}: status {p.returncode}\n{err.decode(errors="replace")[-1500:]}', flush=True)
        os._exit(1)
    return time.perf_counter() - t


builds = {f'{a.recipes:,} shell recipes': ('small', 'rm -rf o; mkdir o', 'make')}
for sh in shells:
    d = f'{work}/small-{sh}'
    os.makedirs(d, exist_ok=True)
    with open(d + '/Makefile', 'w', newline='\n') as f:
        f.write('''objs := $(addprefix o/,$(shell seq RECIPES))
all: $(objs)
$(objs): Makefile
\t@if test -f $@; then rm $@; fi; sed -n 's/all/$(notdir $@)/p' $< > $@.tmp && mv $@.tmp $@
'''.replace('RECIPES', str(a.recipes)))
if a.ffmpeg:
    source = os.path.abspath(a.ffmpeg).replace('\\', '/')
    for sh in shells:
        d = f'{work}/ffmpeg-{sh}'
        if not os.path.exists(d + '/config.h'):
            os.makedirs(d, exist_ok=True)
            print(f'{sh}: configure {run(sh, d, source + "/configure --disable-doc --disable-programs --disable-autodetect"):.0f} s', flush=True)
    builds['FFmpeg: 3 libraries'] = ('ffmpeg', 'make clean', 'make libavutil/libavutil.a libswscale/libswscale.a libswresample/libswresample.a')

found = {}
fast = cores.fast()
for name, (folder, clean, make) in builds.items():
    if a.only and a.only not in name:
        continue
    for j in map(int, a.jobs.split(',')):
        if fast:
            cores.keep(fast if j <= fast.bit_count() else (1 << os.cpu_count()) - 1)
        for _ in range(a.reps if j > 2 else 1):
            for sh in shells:
                run(sh, f'{work}/{folder}-{sh}', clean)
                t = run(sh, f'{work}/{folder}-{sh}', f'{make} -j{j}')
                row = found.setdefault(name, {}).setdefault(sh, {})
                row[j] = min(t, row.get(j, 1e9))
        print(f'{name} -j{j}: ' + ', '.join(f'{sh} {found[name][sh][j]:.2f} s' for sh in shells), flush=True)
        if a.out:
            json.dump(found, open(a.out, 'w'), indent=1)

for name, row in found.items():
    jobs = list(row['qpsh'])
    print(f'\n| {name} | ' + ' | '.join(f'-j{j}' for j in jobs) + ' |\n|---|' + '---:|' * len(jobs))
    for sh, t in row.items():
        print(f'| {sh} | ' + ' | '.join(f'{t[j]:.1f} s ({t[jobs[0]] / t[j]:.1f}×)' for j in jobs) + ' |')
    print('| qpsh is | ' + ' | '.join(f"{row['MSYS2'][j] / row['qpsh'][j]:.1f}× faster" for j in jobs) + ' |')
