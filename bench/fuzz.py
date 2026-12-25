"""Random calls of a tool, answered by qpsh and by the reference.

    python -I bench/fuzz.py sort --ref ssh:USER@HOST [--count 1500] [--seed 1]
    python -I bench/fuzz.py sort --ref C:/msys64/usr/bin/bash.exe

Both run the same script over the same files; the exit status and a checksum
of what was written and said are compared. A case is made from its seed alone,
so `--seed N --count 1` repeats one. Prefer a new coreutils as the reference:
MSYS2's is 8.32, whose sort -V and -h differ from today's.
"""
import argparse, io, os, random, shlex, subprocess, tarfile, tempfile


def sort(r):
    """One call: the input, the options, and options only for qpsh (which has
    to give the same result with little memory, through temporary files)."""
    alphabet = r.choice([b'ab', b'0123456789.- ', b'aAbB \t', bytes(set(range(256)) - {10, 13, 26}), b'xyz019 KMGkm'])
    count, longest = r.choice([0, 1, 5, 200, 3000, 20000]), r.choice([3, 8, 40])
    lines = [bytes(r.choices(alphabet, k=r.randrange(longest))) for _ in range(count)]
    if lines and r.random() < .5:
        lines = r.choices(lines[:max(1, count // 3)], k=count)
    if lines and r.random() < .1:
        lines[r.randrange(count)] = bytes(r.choices(alphabet, k=300000))
    data = b'\n'.join(lines) + (b'\n' if lines and r.random() < .8 else b'')
    opts = [o for o in ('-r', '-u', '-s', '-f', '-b', '-d', '-i') if r.random() < .2]
    if r.random() < .5:
        at = lambda low: f'.{r.randrange(low, 4)}' if r.random() < .3 else ''
        for _ in range(r.randrange(1, 3)):
            field = r.randrange(1, 4)
            key = f'-k{field}{at(1)}' + r.choice(['', '', 'n', 'r', 'f', 'b', 'h', 'V', 'nr'])
            opts.append(key + (f',{field + r.randrange(2)}{at(0)}' if r.random() < .6 else ''))
    elif r.random() < .5:
        opts.append(r.choice(['-n', '-g', '-h', '-V', '-M']))
    if r.random() < .3:
        opts.append('-t' + r.choice([' ', '0', 'a']))
    ours = ['-S', r.choice(['1b', '64K', '200K', '1M', '100M'])] + r.choice([[], [], ['--batch-size=2']])
    return data, opts, ours


TOOLS = {'sort': sort}

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('tool', choices=TOOLS)
a.add_argument('--ref', required=True, help='bash.exe, or ssh:USER@HOST')
a.add_argument('--qpsh', default='target/release/qpsh.exe')
a.add_argument('--count', type=int, default=1500)
a.add_argument('--seed', type=int, default=1)
a = a.parse_args()

with tempfile.TemporaryDirectory(prefix='fuzz') as d:
    calls = {}
    scripts = {'ref': 'export LC_ALL=C\n', 'qpsh': 'export LC_ALL=C\n'}
    for seed in range(a.seed, a.seed + a.count):
        data, opts, ours = TOOLS[a.tool](random.Random(seed))
        calls[str(seed)] = shlex.join([a.tool] + opts)
        with open(f'{d}/{seed}', 'wb') as f:
            f.write(data)
        for who, extra in (('ref', []), ('qpsh', ours)):
            call = shlex.join([a.tool] + extra + opts + [str(seed)])
            scripts[who] += f'c=$( {{ {call}; echo "$?" > status; }} 2>&1 | cksum); echo "{seed} $(cat status) $c"\n'
    for who, text in scripts.items():
        with open(f'{d}/{who}.sh', 'w', newline='\n') as f:
            f.write(text)
    if a.ref.startswith('ssh:'):
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode='w:gz', compresslevel=1) as t:
            for name in list(calls) + ['ref.sh']:
                t.add(f'{d}/{name}', name)
        run = 'd=$(mktemp -d) && cd "$d" && tar xz && bash ref.sh; cd / && rm -r "$d"'
        ref = subprocess.run(['ssh', '-o', 'BatchMode=yes', a.ref[4:], run], input=packed.getvalue(), capture_output=True)
    else:
        ref = subprocess.run([a.ref, '-lc', 'cd "$0" && bash ref.sh', d], capture_output=True)
    ours = subprocess.run([os.path.abspath(a.qpsh), 'qpsh.sh'], cwd=d, capture_output=True)

table = lambda p: {l.split(' ', 1)[0]: l.split(' ', 1)[1] for l in p.stdout.decode().splitlines()}
ref, got = table(ref), table(ours)
bad = [s for s in calls if s not in ref or got.get(s) != ref[s]]
for s in bad[:20]:
    print(f'seed {s}: {calls[s]}\n  reference {ref.get(s)}\n  qpsh      {got.get(s)}')
print(f'{len(calls)} calls, {len(bad)} different ({sum(not r.startswith("0 ") for r in ref.values())} refused by the reference)')
raise SystemExit(bool(bad))
