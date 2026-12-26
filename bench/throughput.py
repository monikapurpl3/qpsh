#!/usr/bin/env python3
"""How fast the tools get through big files, in qpsh and in MSYS2.

  python -I bench/throughput.py --qpsh .../qpsh.exe --msys C:/msys64 --work DIR
         [--only 'NAME;NAME'] [--reps 2] [--out FILE.json]

Inputs are 2 GiB of text like a log (512 MiB for the slow tools), made in DIR
on the first run and read into the file cache before each command, so that
neither the disk nor starting a program counts. DIR needs 9 GB; delete it
afterwards. The time is taken inside the shell. Both must give the same
output; "DIFFERS" says where they don't. All of it takes about ten minutes:
MSYS2's `cut` and `uniq -c` alone need a minute each.

Put qpsh.exe in an ordinary folder, not in Temp, and use one that no virus
scanner exclusion covers for only one of the two.
"""

import argparse
import json
import os
import random
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cores

G, M = 2 << 30, 512 << 20

# name, command, bytes of input (0: as much as it writes)
T = [
    ('cat to a pipe', 'cat big.txt | wc -c', G),
    ('cat to a file', 'cat big.txt > out', G),
    ('wc', 'wc big.txt', G),
    ('wc -l', 'wc -l big.txt', G),
    ('grep, a word', 'grep -c ERROR big.txt', G),
    ('grep, not there', 'grep -c nowhere_in_it big.txt', G),
    ('grep -i', 'grep -ci error big.txt', G),
    ('grep -E', "grep -cE 'ERROR [0-9]+7 .*tion' big.txt", G),
    ('sed s///', "sed 's/ERROR/error/' big.txt > out", G),
    ('awk, sum a field', "awk '{s+=$3} END {print s}' big.txt", G),
    ('awk, count words', "awk '{for(i=4;i<=NF;i++)n[$i]++} END{print length(n)}' mid.txt", M),
    ('cut', "cut -d' ' -f2,3 big.txt > out", G),
    ('tr', 'tr a-z A-Z < big.txt > out', G),
    ('tail -n', 'tail -n 10000000 big.txt > out', 0),
    ('head -n', 'head -n 10000000 big.txt > out', 0),
    ('sort', 'sort mid.txt > out', M),
    ('sort -n -k3', 'sort -n -k3,3 mid.txt > out', M),
    ('uniq -c', 'uniq -c big.txt > out', G),
    ('md5sum', 'md5sum < big.txt', G),
    ('sha1sum', 'sha1sum < big.txt', G),
    ('sha256sum', 'sha256sum < big.txt', G),
    ('sha512sum', 'sha512sum < big.txt', G),
    ('b2sum', 'b2sum < big.txt', G),
    ('cksum', 'cksum big.txt', G),
    ('base64', 'base64 mid.txt > out', M),
    ('base64 -d', 'base64 -d mid.b64 > out', M * 4 // 3),
    ('gzip', 'gzip -c mid.txt > out', M),
    ('gzip -d', 'gzip -dc mid.gz > out', M),
    ('zstd', 'zstd -q -c big.txt > out', G),
    ('zstd -T1', 'zstd -q -T1 -c big.txt > out', G),
    ('zstd -d', 'zstd -q -dc big.zst > out', G),
    ('xz -T1', 'head -c 67108864 mid.txt | xz -T1 -c > out', 64 << 20),
    ('xz', 'xz -T0 -c mid.txt > out', M),
    ('xz -d', 'xz -dc mid.xz > out', M),
    ('tar c', 'tar cf out big.txt', G),
    ('tar x', 'tar xf big.tar -C x', G),
]
# Inputs made from the text, by MSYS2's tools.
MADE = {'mid.gz': 'gzip -c mid.txt', 'big.zst': 'zstd -q -T8 -c big.txt', 'mid.xz': 'xz -T8 -c mid.txt',
        'big.tar': 'tar cf - big.txt', 'mid.b64': 'base64 mid.txt'}
# Their compressed bytes may differ: gzip's and zstd's depend on the threads.
ANY_SIZE = {'gzip', 'zstd', 'zstd -T1', 'xz -T1', 'xz', 'tar c'}


def text(path, size):
    """Lines of a time, a level, a number and words: 40,000 made-up ones,
    as frequent as Zipf's law says. The same 64 MiB in ever new order."""
    letters = 'etaoinshrdlucmfwypvbgkjqxz'
    words = [''.join(random.choices(letters, weights=range(27, 1, -1), k=random.randint(2, 10))) for _ in range(40000)]
    often, total = [], 0
    for i in range(len(words)):
        total += 1 / (i + 3)
        often.append(total)
    lines, n = [], 0
    while n < 64 << 20:
        level = random.choice(['INFO', 'INFO', 'INFO', 'WARN', 'ERROR'])
        said = ' '.join(random.choices(words, cum_weights=often, k=random.randint(4, 14)))
        lines.append(f'{len(lines) * 7919 % 86400:05d} {level} {random.randrange(10**6)} {said}\n')
        n += len(lines[-1])
    with open(path, 'wb') as f:
        while size > 0:
            random.shuffle(lines)
            b = ''.join(lines).encode()[:size]
            if len(b) == size:
                b = b[:-1] + b'\n'
            f.write(b)
            size -= len(b)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--qpsh', required=True)
    p.add_argument('--msys', required=True)
    p.add_argument('--work', required=True)
    p.add_argument('--only', help='names separated by semicolons')
    p.add_argument('--reps', type=int, default=2)
    p.add_argument('--out')
    a = p.parse_args()
    cores.keep()
    work = os.path.abspath(a.work)
    os.makedirs(os.path.join(work, 'x'), exist_ok=True)
    at = lambda name: os.path.join(work, name)
    todo = [t for t in T if not a.only or t[0] in a.only.split(';')]

    base = {k: v for k, v in os.environ.items() if k not in ('BASH_ENV', 'ENV', 'CDPATH', 'GLOBIGNORE')}
    windows = os.environ.get('SystemRoot', 'C:\\Windows')
    system = f'{windows}\\System32;{windows}'
    usr = os.path.join(os.path.abspath(a.msys), 'usr', 'bin')
    shells = {
        'msys': ([os.path.join(usr, 'bash.exe'), '--noprofile', '--norc', '-c'],
                 dict(base, PATH=f'{usr};{system}', MSYSTEM='MSYS', CHERE_INVOKING='1', LC_ALL='C.UTF-8')),
        'qpsh': ([os.path.abspath(a.qpsh), '-c'], dict(base, PATH=system, LC_ALL='C.UTF-8')),
    }

    random.seed(7)
    for name, size in (('big.txt', G), ('mid.txt', M)):
        if not os.path.exists(at(name)):
            text(at(name), size)
    for name, cmd in MADE.items():
        if not os.path.exists(at(name)) and any(name in t[1] for t in todo):
            subprocess.run(shells['msys'][0] + [f'{cmd} > {name}'], env=shells['msys'][1], cwd=work, check=True)

    outputs = [at('out'), at('x/big.txt')]
    results = {}
    print(f'{"":18} {"input":>8} {"MSYS2":>17} {"qpsh":>19}')
    for name, cmd, size in todo:
        block = bytearray(8 << 20)
        for f in ['big.txt', 'mid.txt', *MADE]:
            if f in cmd:
                with open(at(f), 'rb', buffering=0) as h:
                    while h.readinto(block):
                        pass
        best, said = {}, {}
        for rep in range(a.reps):
            if best.get('msys', 0) > 10:
                break  # long enough to count once
            for s in ('msys', 'qpsh') if rep % 2 == 0 else ('qpsh', 'msys'):
                for f in outputs:
                    if os.path.exists(f):
                        os.remove(f)
                script = f'a=$EPOCHREALTIME; {cmd}; st=$?; b=$EPOCHREALTIME; echo "T $st $((${{b/[.,]/}}-${{a/[.,]/}}))"'
                r = subprocess.run(shells[s][0] + [script], env=shells[s][1], cwd=work, stdin=subprocess.DEVNULL, capture_output=True)
                shown, _, last = r.stdout.decode('utf-8', 'replace').rpartition('T ')
                status, us = last.split()
                best[s] = min(best.get(s, 1e18), int(us) / 1e6)
                sizes = []
                for f in outputs:  # on the disk before the next one starts
                    if os.path.exists(f):
                        with open(f, 'r+b') as h:
                            os.fsync(h.fileno())
                        sizes.append(0 if name in ANY_SIZE else os.path.getsize(f))
                size = size or sum(sizes)
                # MSYS2's checksums say '*' for binary, which is the same there.
                said[s] = (shown.strip().replace(' *', '  '), status, sizes)
        same = said['msys'] == said['qpsh']
        results[name] = dict(cmd=cmd, size=size, same=same, **best)
        rate = {s: size / t / 1e9 for s, t in best.items()}
        print(f'{name:18} {size >> 20:4} MiB {best["msys"]:7.2f} s {rate["msys"]:5.2f} GB/s {best["qpsh"]:7.2f} s {rate["qpsh"]:5.2f} GB/s '
              f'{best["msys"] / best["qpsh"]:6.2f}x{"" if same else "  DIFFERS: " + str(said)[:300]}', flush=True)
        if a.out:
            with open(a.out, 'w') as h:
                json.dump(results, h, indent=1)


if __name__ == '__main__':
    main()
