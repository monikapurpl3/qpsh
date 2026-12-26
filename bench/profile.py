"""Where the time goes in each part of qpsh and of MSYS2, with VTune.

    python -I bench/profile.py --qpsh EXE --msys C:/msys64 --work DIR [--only NAME;NAME]

Each part does the same work in both. The time is that of a run without VTune (the best of
three); the shares are of processor time, sampled in hardware: the tool's
own code, the layer under it (msys-2.0.dll, or ntdll and the like in qpsh), Windows' kernel
and Defender's filter in it. Needs VTune and an administrator's console.
Prints a table in Markdown; --out keeps the numbers.
"""
import argparse, csv, io, json, os, shutil, subprocess, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cores

LOG = "awk 'BEGIN { srand(1); for (i = 0; i < 2000000; i++) printf \"2026-12-%02d %05d %s request %d took %d ms\\n\", i % 28 + 1, i, i % 50 ? \"INFO\" : \"ERROR\", rand() * 100000, rand() * 900 }' > log"
PARTS = [  # part, name, what is run
    ('shell', 'loop, arithmetic, `[[ ]]`', 'for ((i=0;i<300000;i++)); do [[ $i == *7* ]] && n=$((n+i)); done'),
    ('shell', 'functions, `local`, `${x%.*}`', 'f() { local a=$1; r=${a%.*}; }; for ((i=0;i<100000;i++)); do f a.$i.c; done'),
    ('shell', '`while read`', 'head -n 200000 log > l; while read -r a b c d; do n=$c; done < l'),
    ('shell', '`x=$(echo hi)`', 'for ((i=0;i<300;i++)); do x=$(echo hi); done'),
    ('shell', '`echo x | cat`', 'for ((i=0;i<200;i++)); do echo x | cat; done'),
    ('shell', 'start a Windows program', 'for ((i=0;i<100;i++)); do C:/Windows/System32/hostname.exe; done'),
    ('make', '5,000 targets, nothing to do', 'make -f mk5000'),
    ('make', '300 recipes with `echo > file`, -j16', 'make -f mk300 clean; make -j16 -f mk300'),
    ('files', '`cat`', 'cat log log log log > out'),
    ('files', '`cp -r`, 1,000 files', 'rm -rf t2; cp -r tree t2'),
    ('files', '`find | xargs grep -l`', 'find tree -type f | xargs grep -l 77'),
    ('files', '`ls -lR`', 'ls -lR tree'),
    ('text', '`grep -c`', 'grep -c ERROR log'),
    ('text', '`grep -E`', "grep -cE 'ERROR .* [0-9]+7 took [1-3]'  log"),
    ('text', '`sed s///`', 's=$(sed s/ERROR/error/ log | tail -n 1)'),
    ('text', '`awk`, a sum', "awk '{ s += $6 } END { print s }' log"),
    ('text', '`cut`', "cut -d' ' -f2,4 log > out"),
    ('text', '`tr`', 'tr a-z A-Z < log > out'),
    ('text', '`wc`', 'wc log'),
    ('text', '`sort`', 'sort log > out'),
    ('text', '`sort -n -k5`', 'sort -n -k5,5 log > out'),
    ('text', '`uniq -c`', 'uniq -c log > out'),
    ('text', '`diff`', "sed '1000~5000s/took/TOOK/' log > log2; diff log log2 > out"),
    ('data', '`sha256sum`', 'sha256sum log'),
    ('data', '`gzip`', 'gzip -c log > out'),
    ('data', '`gzip -d`', 'gzip -dc log.gz > out'),
    ('data', '`xz -T1`', 'head -c 8000000 log | xz -T1 > out'),
    ('data', '`zstd`', 'zstd -qc log > out'),
    ('data', '`tar c`', 'tar cf out.tar log tree'),
    ('data', '`tar x`, one big file', 'tar xOf big.tar > out'),
]
KERNEL = {'ntoskrnl.exe', 'ntfs.sys', 'fltmgr.sys', 'win32kfull.sys', 'win32kbase.sys', 'npfs.sys', 'hal.dll', 'cng.sys', 'ksecdd.sys', 'storport.sys', 'stornvme.sys', 'volsnap.sys', 'fvevol.sys', 'partmgr.sys', 'classpnp.sys', 'disk.sys', 'refs.sys', 'condrv.sys', 'win32k.sys', 'afd.sys', 'bindflt.sys', 'fileinfo.sys', 'luafv.sys', 'wof.sys', 'cldflt.sys', 'intelppm.sys'}

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('--qpsh', required=True)
a.add_argument('--msys', required=True)
a.add_argument('--work', required=True)
a.add_argument('--only', default='')
a.add_argument('--out')
a.add_argument('--vtune', default='C:/Program Files (x86)/Intel/oneAPI/vtune/latest/bin64/vtune.exe')
a = a.parse_args()
cores.keep()
work, qpsh = os.path.abspath(a.work), os.path.abspath(a.qpsh)
os.makedirs(work, exist_ok=True)
system = 'C:\\Windows\\System32;C:\\Windows'
base = {k: v for k, v in os.environ.items() if k.upper() not in ('PATH', 'BASH_ENV', 'ENV')}
shells = {
    'msys': ([a.msys + '/usr/bin/bash.exe', '--noprofile', '--norc'], dict(base, PATH=os.path.abspath(a.msys + '/usr/bin') + ';' + system, MSYSTEM='MSYS')),
    'qpsh': ([qpsh], dict(base, PATH=system)),
}
run = lambda sh, args, pre=[]: subprocess.run(pre + shells[sh][0] + args, cwd=work, env=shells[sh][1], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
if not os.path.exists(work + '/big.tar'):
    r = run('qpsh', ['-c', LOG + '''
        gzip -c log > log.gz; tar cf big.tar log
        for ((d = 0; d < 20; d++)); do mkdir -p tree/d$d; for ((f = 0; f < 50; f++)); do echo "file $f of $d" > tree/d$d/f$f.txt; done; done
        { printf 'all:'; printf ' tree/d0/f0.txt.%d' {1..5000}; printf '\\n%%:;@:\\n'; for ((i = 1; i <= 5000; i++)); do echo "tree/d0/f0.txt.$i: log"; done; } > mk5000
        printf 'all: $(addprefix m/,$(shell seq 300))\\nm/%%: ; @mkdir -p m; echo $* > $@\\nclean: ; @rm -rf m\\n' > mk300
    '''])
    assert r.returncode == 0, r.stderr


def layers(result):
    """Processor time by whose code it is."""
    p = subprocess.run([a.vtune, '-report', 'hotspots', '-r', result, '-group-by', 'module', '-format', 'csv', '-csv-delimiter', ';'], capture_output=True, text=True)
    t = dict.fromkeys(('own', 'layer', 'kernel', 'defender'), 0.0)
    for row in csv.DictReader(io.StringIO(p.stdout), delimiter=';'):
        m, s = row['Module'].lower(), float(row['CPU Time'])
        if m.startswith('wd') and m.endswith('.sys'):
            t['defender'] += s
        elif m in KERNEL or m.endswith('.sys'):
            t['kernel'] += s
        elif m == 'msys-2.0.dll' or m in ('ntdll.dll', 'kernelbase.dll', 'kernel32.dll', 'ucrtbase.dll', '[outside any module]', 'apphelp.dll', 'sechost.dll', 'advapi32.dll', 'rpcrt4.dll', 'bcryptprimitives.dll', 'msvcrt.dll', 'user32.dll'):
            t['layer'] += s
        else:
            t['own'] += s
    return t


found = []
for part, name, code in PARTS:
    if a.only and name not in a.only.split(';'):
        continue
    with open(work + '/w.sh', 'w', newline='\n') as f:
        f.write(code + '\n')
    row = {'part': part, 'name': name, 'code': code}
    for sh in shells:
        best = 1e9
        for _ in range(3):
            t0 = time.perf_counter()
            r = run(sh, ['w.sh'])
            best = min(best, time.perf_counter() - t0)
        result = f'{work}/vtune-result'
        shutil.rmtree(result, ignore_errors=True)
        run(sh, ['w.sh'], [a.vtune, '-collect', 'hotspots', '-knob', 'sampling-mode=hw', '-r', result, '-q', '--'])
        row[sh] = dict(layers(result), time=best, status=r.returncode)
        shutil.rmtree(result, ignore_errors=True)
    found.append(row)
    print(name, {s: {k: round(v, 3) for k, v in row[s].items()} for s in shells}, flush=True)
    if a.out:
        json.dump(found, open(a.out, 'w'), indent=1)

show = lambda s: f'{s:.2f} s' if s >= .995 else f'{s * 1000:.0f} ms'


def shares(r):
    total = sum(r[k] for k in ('own', 'layer', 'kernel', 'defender')) or 1
    return ' | '.join([show(total)] + [f'{r[k] / total:.0%}' for k in ('own', 'layer', 'kernel', 'defender')])


print('\n| | MSYS2 | qpsh | | MSYS2: CPU | tool | msys-2.0.dll | kernel | Defender | qpsh: CPU | own code | Windows\' DLLs | kernel | Defender |')
print('|---|' + '---:|' * 13)
for r in found:
    print(f"| {r['name']} | {show(r['msys']['time'])} | {show(r['qpsh']['time'])} | {r['msys']['time'] / r['qpsh']['time']:.1f}× | {shares(r['msys'])} | {shares(r['qpsh'])} |")
