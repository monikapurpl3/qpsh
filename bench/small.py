#!/usr/bin/env python3
"""What small commands cost in a shell, in qpsh and in MSYS2.

  python -I bench/small.py --qpsh .../qpsh.exe --msys C:/msys64 --work DIR
         [--reps 10] [--out FILE.json]

Each is timed from the outside, so starting the shell is part of it, in both
shells in turns. Shown are the fastest and the slowest run: what somebody else
does on the PC meanwhile is in there. All of it takes about four minutes,
nearly all of them in MSYS2.

Put qpsh.exe in an ordinary folder, not in Temp.
"""

import argparse
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cores

MANY = 'for ((i=0;i<%d;i++)); do %s; done'
# What the page says, the command, how many things it does (1: show the whole).
T = [
    ('300 × `x=$(echo hi)`', MANY % (300, 'x=$(echo hi)'), 1),
    ('200 × `echo x \\| cat`', MANY % (200, 'echo x | cat > /dev/null'), 1),
    ('200 × `sed` on a small file', MANY % (200, 'sed s/a/b/ small.txt > /dev/null'), 1),
    ('a loop, 100,000 steps', MANY % (100000, ':'), 1),
    ('50,000 function calls', 'f() { :; }; ' + MANY % (50000, 'f'), 1),
    ('50,000 × `${x##*/}` and `${x%%.*}`', 'x=/usr/share/doc/file.tar.gz; ' + MANY % (50000, 'a=${x##*/}; b=${x%%.*}'), 1),
    ('`while read` over 20,000 lines', 'while read -r l; do :; done < lines.txt', 1),
    ('`make`, 3,000 targets, nothing to do', 'make -s -f noop.mk', 1),
    ('`make -j8`, 200 recipes with `sed` and `mv`', 'rm -rf o; mkdir o; make -s -j8 -f some.mk', 1),
    ('starting the shell itself', ':', 1),
    ('starting a Windows program', MANY % (50, 'hostname.exe > /dev/null'), 50),
]


def inputs():
    with open('small.txt', 'w', newline='\n') as f:
        f.write('a line with an a\n' * 20)
    with open('lines.txt', 'w', newline='\n') as f:
        f.writelines(f'line {i} of some text\n' for i in range(20000))
    os.makedirs('n', exist_ok=True)
    for i in range(3000):
        open(f'n/{i}', 'w').close()
    with open('noop.mk', 'w', newline='\n') as f:
        f.write('all: $(addprefix n/,$(shell seq 0 2999))\nn/%: small.txt\n\ttouch $@\n')
    with open('some.mk', 'w', newline='\n') as f:
        f.write('all: $(addprefix o/,$(shell seq 1 200))\no/%: small.txt\n\tsed s/a/$*/ $< > $@.t && mv $@.t $@\n')
    os.utime('small.txt', (0, 0))


def shown(a, b):
    """18-25 ms, 4.6-5.1 s."""
    if b >= 1:
        a, b, unit = f'{a:.1f}', f'{b:.1f}', 's'
    else:
        a, b, unit = f'{a * 1000:.0f}', f'{b * 1000:.0f}', 'ms'
    return f'{a} {unit}' if a == b else f'{a}–{b} {unit}'


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--qpsh', required=True)
    p.add_argument('--msys', required=True)
    p.add_argument('--work', required=True)
    p.add_argument('--reps', type=int, default=10)
    p.add_argument('--out')
    a = p.parse_args()
    cores.keep()
    qpsh, msys = os.path.abspath(a.qpsh), os.path.abspath(a.msys)
    out = a.out and os.path.abspath(a.out)
    os.makedirs(a.work, exist_ok=True)
    os.chdir(a.work)
    inputs()
    base = {k: v for k, v in os.environ.items() if k not in ('BASH_ENV', 'ENV', 'CDPATH', 'GLOBIGNORE', 'MAKEFLAGS')}
    windows = os.environ.get('SystemRoot', 'C:\\Windows')
    system = f'{windows}\\System32;{windows}'
    usr = os.path.join(msys, 'usr', 'bin')
    shells = {
        'msys': ([os.path.join(usr, 'bash.exe'), '--noprofile', '--norc', '-c'], dict(base, PATH=f'{usr};{system}', MSYSTEM='MSYS', CHERE_INVOKING='1')),
        'qpsh': ([qpsh, '-c'], dict(base, PATH=system)),
    }
    print('| | MSYS2 | qpsh |\n|---|---:|---:|')
    results = {}
    for name, cmd, parts in T:
        runs = {'msys': [], 'qpsh': []}
        for rep in range(a.reps):
            if rep > 2 and max(runs['msys']) > 3:
                break  # long enough for three to do
            for s in ('msys', 'qpsh') if rep % 2 == 0 else ('qpsh', 'msys'):
                t = time.perf_counter()
                r = subprocess.run(shells[s][0] + [cmd], env=shells[s][1], stdin=subprocess.DEVNULL, capture_output=True)
                runs[s].append((time.perf_counter() - t) / parts)
                if r.returncode or r.stderr:
                    sys.exit(f'{s}: {cmd}: status {r.returncode}: {r.stderr.decode("utf-8", "replace")[:500]}')
        results[name] = dict(cmd=cmd, runs=runs)
        print(f'| {name} | {shown(min(runs["msys"]), max(runs["msys"]))} | {shown(min(runs["qpsh"]), max(runs["qpsh"]))} |', flush=True)
        if out:
            with open(out, 'w') as h:
                json.dump(results, h, indent=1)


if __name__ == '__main__':
    main()
