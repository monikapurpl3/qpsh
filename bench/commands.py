"""Time every qpsh command against MSYS2 on the same workloads.

  python -I bench/commands.py --qpsh C:/path/qpsh.exe --qbin DIR --msys C:/msys64 \
      --work DIR [--extra DIR] [--reps 3] [--only NAME,...] [--out results.json]

--qbin: qpsh's installed tools (first on PATH for qpsh). --extra: a usr/bin
with MSYS2 packages that C:/msys64 lacks (m4, patch, tree), run with
MSYS2's runtime.

Each workload runs in both shells with the time taken inside the shell
($EPOCHREALTIME around the command), so shell startup isn't counted.
"bulk" workloads run a command once on large inputs; "call" workloads run
it LOOP times from a shell loop and report the time per call (for qpsh an
in-process applet, for MSYS2 a fork and exec). The outputs (the file `out`)
of both shells are compared, so a workload that fails fast is caught.

Keep qpsh in an ordinary folder, not in Temp: Microsoft Defender scans the
files a program writes either at once or when they are first opened, and
that depends on the program and where it is (from Temp, reading 5,000
files back took 18 s instead of 0.5 s; so does reading what MSYS2's tar
unpacked). Look at "tar x + read" next to "tar x".
"""
import argparse, hashlib, json, os, random, shutil, subprocess, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cores

LOOP = 50

# (name, kind, command, options). Commands run in an empty directory with
# the fixtures in ../fx. Options: pre (untimed setup), cmp=False (outputs
# legitimately differ: times, owners, random), msys=False (no MSYS2 tool).
W = []


def bulk(name, cmd, **o):
    W.append(dict(name=name, kind='bulk', cmd=cmd, **o))


def call(name, cmd, **o):
    W.append(dict(name=name, kind='call', cmd=cmd, **o))


# ---------------------------------------------------------------- text
bulk('cat', 'cat ../fx/big.txt > out')
bulk('tac', 'tac ../fx/big.txt > out')
bulk('head', 'head -n 150000 ../fx/big.txt > out')
bulk('tail', 'tail -n 150000 ../fx/big.txt > out')
bulk('wc', 'wc ../fx/big.txt > out')
bulk('wc -l', 'wc -l ../fx/big.txt > out')
bulk('tee', 'tee out < ../fx/big.txt > /dev/null')
bulk('rev', 'rev ../fx/big.txt > out')
bulk('fold', 'fold -w 30 ../fx/big.txt > out')
bulk('expand', 'expand ../fx/tabs.txt > out')
bulk('unexpand', 'unexpand -a ../fx/spaces.txt > out')
bulk('nl', 'nl ../fx/big.txt > out')
bulk('diff', 'diff ../fx/a.txt ../fx/b.txt > out')
bulk('diff -u', 'diff -u ../fx/a.txt ../fx/b.txt > out')
bulk('cmp', 'cmp ../fx/bin.dat ../fx/bin2.dat > out', cmp=False)  # "byte" is "char" in old diffutils
bulk('base64', 'base64 ../fx/bin.dat > out')
bulk('base64 -d', 'base64 -d ../fx/bin.b64 > out')
bulk('base32', 'base32 ../fx/bin1m.dat > out')
bulk('od', 'od -An -tx1 ../fx/bin1m.dat > out')
bulk('hexdump', 'hexdump -C ../fx/bin1m.dat > out')
bulk('strings', 'strings ../fx/bin.dat > out')
for h in ['md5sum', 'sha1sum', 'sha224sum', 'sha256sum', 'sha384sum', 'sha512sum', 'b2sum', 'cksum']:
    # MSYS2 marks binary mode with `*`: only the sums are compared.
    bulk(h, f"{h} ../fx/bin.dat | cut -d' ' -f1 > out")
bulk('sort', 'sort ../fx/words.txt > out')
bulk('sort -n', 'sort -n ../fx/nums.txt > out')
bulk('sort -u', 'sort -u ../fx/words.txt > out')
bulk('sort -k', 'sort -k3,3n -k1,1 ../fx/big.txt > out')
bulk('sort -S (temporary files)', 'sort -S 1M ../fx/words.txt > out')
bulk('uniq', 'uniq ../fx/sorted.txt > out')
bulk('uniq -c', 'uniq -c ../fx/sorted.txt > out')
bulk('cut', "cut -d' ' -f2,4 ../fx/big.txt > out")
bulk('cut -c', 'cut -c3-12 ../fx/big.txt > out')
bulk('paste', 'paste ../fx/a.txt ../fx/b.txt > out')
bulk('join', 'join ../fx/s1.txt ../fx/s2.txt > out')
bulk('comm', 'comm ../fx/s1.txt ../fx/s2.txt > out')
bulk('tr', 'tr a-z A-Z < ../fx/big.txt > out')
bulk('tr -d', "tr -d 'aeiou' < ../fx/big.txt > out")
bulk('shuf', 'shuf ../fx/words.txt > out', cmp=False)
bulk('column', 'column -t ../fx/cols.txt > out')
bulk('tsort', 'tsort ../fx/graph.txt > out', cmp=False)
bulk('numfmt', 'numfmt --to=iec < ../fx/nums.txt > out')
bulk('split', 'split -l 5000 ../fx/big.txt part_ && cat part_* > out')
bulk('csplit', "csplit -s -f cs_ ../fx/a.txt 5000 '{15}' && cat cs_* > out")
bulk('xargs', 'xargs -n 500 echo < ../fx/nums.txt > out')
bulk('seq', 'seq 1000000 > out')
bulk('factor', 'factor < ../fx/primes.txt > out')
bulk('yes', 'yes abc | head -n 2000000 > out')
bulk('iconv', 'iconv -f UTF-8 -t UTF-16LE ../fx/big.txt > out')
bulk('dos2unix', 'cp ../fx/crlf.txt out && dos2unix -q out')
bulk('unix2dos', 'cp ../fx/a.txt out && unix2dos -q out')
bulk('grep -c', 'grep -c the ../fx/big.txt > out')
bulk('grep re', "grep -E 'a[0-9]+b|x[a-f]{3}' ../fx/big.txt > out")
bulk('grep -i', 'grep -i ALPHA ../fx/big.txt > out')
bulk('grep -v', 'grep -v e ../fx/big.txt > out')
bulk('grep -F -f', 'grep -F -f ../fx/pats.txt ../fx/big.txt > out')
bulk('grep -w', 'grep -w kab ../fx/big.txt > out')
bulk('grep -r', 'grep -r needle ../fx/tree > out', cmp=False)
bulk('sed s', "sed 's/a/b/g' ../fx/big.txt > out")
bulk('sed -n p', "sed -n '/ka/p' ../fx/big.txt > out")
bulk('sed -E', "sed -E 's/([a-z]+) ([0-9]+)/\\2 \\1/' ../fx/big.txt > out")
bulk('sed y', "sed 'y/abc/xyz/' ../fx/big.txt > out")
bulk('awk sum', "awk '{s+=$3} END{print s}' ../fx/big.txt > out")
bulk('awk print', "awk '{print $4, $1}' ../fx/big.txt > out")
bulk('awk assoc', "awk '{a[$1]++} END{n=0; for(k in a) n++; print n}' ../fx/words.txt > out")
bulk('awk regex', "awk '/ab[c-k]/ {n++} END{print n}' ../fx/big.txt > out")
bulk('awk printf', "awk '{printf \"%-10s %8.2f\\n\", $1, $3/7}' ../fx/big.txt > out")
bulk('awk gsub', "awk '{gsub(/a/, \"b\"); print}' ../fx/big.txt > out")

# ---------------------------------------------------------------- files
bulk('find', 'find ../fx/tree > out', cmp=False)
bulk('find -name', "find ../fx/tree -name '*.c' > out", cmp=False)
bulk('find -type', 'find ../fx/tree -type f -size +0 > out', cmp=False)
bulk('ls -R', 'ls -R ../fx/tree > out')
bulk('ls -lR', 'ls -lR ../fx/tree > out', cmp=False)
bulk('du', 'du -s ../fx/tree > out', cmp=False)
bulk('stat', 'stat ../fx/tree/d1/* > out', cmp=False)
bulk('cp -r', 'cp -r ../fx/tree t2')
bulk('rm -r', 'rm -r t2', pre='cp -r ../fx/tree t2')
bulk('mv', 'mv t2 t3', pre='cp -r ../fx/tree t2')
bulk('mkdir', 'mkdir d{1..2000}')
bulk('rmdir', 'rmdir d{1..2000}', pre='mkdir d{1..2000}')
bulk('touch', 'touch f{1..2000}')
bulk('chmod -R', 'chmod -R 755 t2', pre='cp -r ../fx/tree t2')
bulk('ln -s', 'ln -s ../fx/big.txt l{1..300}', cmp=False)
bulk('install', 'install -m 644 ../fx/big.txt out')
bulk('file', 'file ../fx/tree/d1/* > out', cmp=False)
bulk('tree', 'tree ../fx/tree > out', cmp=False)
bulk('gzip', 'gzip -c ../fx/big.txt > out.gz && gzip -dc out.gz > out')
bulk('gunzip', 'gunzip -c ../fx/big.txt.gz > out')
bulk('zcat', 'zcat ../fx/big.txt.gz > out')
bulk('xz', 'xz -c ../fx/mid.txt > out.xz && xz -dc out.xz > out')
bulk('unxz', 'xz -dc ../fx/big.txt.xz > out')
bulk('lzma', 'lzma -c ../fx/mid.txt > out.lz && lzma -dc out.lz > out')
bulk('bzip2', 'bzip2 -c ../fx/mid.txt > out.bz2 && bzip2 -dc out.bz2 > out')
bulk('bunzip2', 'bunzip2 -c ../fx/big.txt.bz2 > out')
bulk('zstd', 'zstd -q -c ../fx/big.txt > out.zst && zstd -q -dc out.zst > out')
bulk('unzstd', 'zstd -q -dc ../fx/big.txt.zst > out')
bulk('tar c', 'tar cf out.tar -C ../fx tree && tar tf out.tar | sort > out')
bulk('tar x', 'tar xf ../fx/t.tar && find tree -type f | sort > out')
# Unpacking and copying as they are used: the files are read afterwards.
# Virus scanners make either the writer or the first reader wait.
bulk('tar x + read', 'tar xf ../fx/t.tar && grep -rc needle tree | sort > out')
bulk('cp -r + read', 'cp -r ../fx/tree t2 && grep -rc needle t2 | sort > out')
bulk('tar cz', 'tar czf out.tgz -C ../fx tree && tar tzf out.tgz | sort > out')
bulk('tar xJ', 'tar xJf ../fx/t.tar.xz && find tree -type f | sort > out')
bulk('m4', 'm4 ../fx/loop.m4 > out')
bulk('patch', 'patch -s -o out ../fx/a.txt < ../fx/ab.diff')
bulk('make', 'make -s -f ../fx/Makefile > out')
bulk('make -n', 'make -n -f ../fx/Makefile > out')

# ---------------------------------------------------------------- per call
for c in ['cat ../fx/small.txt', 'head -1 ../fx/small.txt', 'tail -1 ../fx/small.txt', 'wc -l ../fx/small.txt',
          'sort ../fx/small.txt', 'uniq ../fx/small.txt', 'cut -c1-3 ../fx/small.txt', 'tr a b < ../fx/small.txt',
          'grep x ../fx/small.txt', 'sed s/a/b/ ../fx/small.txt', "awk '{print $1}' ../fx/small.txt",
          'basename /a/b/c.txt .txt', 'dirname /a/b/c', 'realpath ../fx', 'readlink -f ../fx', 'date +%s', 'uname -a',
          'id -u', 'whoami', 'hostname', 'nproc', 'pwd', 'env', 'printenv PATH', 'expr 1 + 2', 'seq 10',
          'ls ../fx', 'ls -l ../fx', 'stat ../fx/small.txt', 'touch t', 'mkdir -p x/y', 'cp ../fx/small.txt c',
          'mv c c2', 'rm -f c2', 'ln -sf ../fx/small.txt lnk', 'chmod 644 ../fx/small.txt', 'mktemp -u',
          'which ls', 'find ../fx -maxdepth 1', 'diff ../fx/small.txt ../fx/small.txt', 'md5sum ../fx/small.txt',
          'sha256sum ../fx/small.txt', 'od -c ../fx/small.txt', 'base64 ../fx/small.txt', 'gzip -c ../fx/small.txt',
          'tar cf - ../fx/small.txt', 'xz -c ../fx/small.txt', 'test -f ../fx/small.txt', 'true', 'printf x',
          'echo x', 'sleep 0', 'df .', 'du -s ../fx/small.txt', 'file ../fx/small.txt', 'iconv -f UTF-8 -t UTF-16 ../fx/small.txt',
          'cksum ../fx/small.txt', 'tac ../fx/small.txt', 'rev ../fx/small.txt', 'nl ../fx/small.txt', 'fold ../fx/small.txt',
          'paste ../fx/small.txt ../fx/small.txt', 'comm ../fx/small.txt ../fx/small.txt', 'join ../fx/small.txt ../fx/small.txt',
          'getconf PAGESIZE', 'logname', 'groups', 'tty', 'arch', 'cal 1 2026', 'factor 1234567', 'numfmt --to=iec 123456',
          'shuf -n1 ../fx/small.txt', 'tsort ../fx/small.txt', 'column ../fx/small.txt', 'truncate -s 0 tr', 'dd if=../fx/small.txt of=o3 status=none', 'unlink lnk2',
          'dos2unix -q -n ../fx/small.txt o2', 'tree ../fx/tree/d1', 'm4 ../fx/small.txt', 'make -v', 'patch -v', 'ps']:
    pre = 'ln -s ../fx/small.txt lnk2' if c.startswith('unlink') else ''
    call(c.split()[0] if c.split()[0] not in [w['name'] for w in W if w['kind'] == 'call'] else c, c, pre=pre)

# ---------------------------------------------------------------- shell
SHELL = [
    ('for loop', 'for ((i=0;i<200000;i++)); do :; done'),
    ('while arith', 'i=0; while (( i < 100000 )); do (( i++ )); done'),
    ('assign', 'for ((i=0;i<100000;i++)); do x=abc; done'),
    ('function call', 'f() { :; }; for ((i=0;i<100000;i++)); do f; done'),
    ('local', 'g() { local a=1; }; for ((i=0;i<100000;i++)); do g; done'),
    ('[[ ]]', 'for ((i=0;i<100000;i++)); do [[ $i == *5* ]]; done'),
    ('[ ]', 'for ((i=0;i<100000;i++)); do [ "$i" -gt 5 ]; done'),
    ('test', 'for ((i=0;i<100000;i++)); do test "$i" -gt 5; done'),
    ('case', 'for ((i=0;i<100000;i++)); do case "f$i.c" in *.h) ;; *.c) ;; esac; done'),
    ('echo > /dev/null', 'for ((i=0;i<100000;i++)); do echo x > /dev/null; done'),
    ('echo > file', 'for ((i=0;i<20000;i++)); do echo x > o; done'),
    ('printf -v', 'for ((i=0;i<100000;i++)); do printf -v x "%05d" $i; done'),
    ('${x//}', 'x=abcabcabcabc; for ((i=0;i<100000;i++)); do y=${x//b/X}; done'),
    ('${x%}', 'x=dir/file.tar.gz; for ((i=0;i<100000;i++)); do y=${x%%.*}; done'),
    ('array append', 'a=(); for ((i=0;i<100000;i++)); do a+=($i); done'),
    ('array read', 'a=($(seq 10000)); for ((i=0;i<100000;i++)); do y=${a[i%10000]}; done'),
    ('assoc', 'declare -A m; for ((i=0;i<50000;i++)); do m[k$i]=$i; done; for k in "${!m[@]}"; do :; done'),
    ('read loop', 'while read -r l; do :; done < ../fx/mid.txt'),
    ('read -a', 'while read -ra w; do :; done < ../fx/a.txt'),
    ('mapfile', 'mapfile -t L < ../fx/mid.txt'),
    ('$(builtin)', 'for ((i=0;i<300;i++)); do x=$(echo hi); done'),
    ('$(command)', 'for ((i=0;i<200;i++)); do x=$(cat ../fx/small.txt); done'),
    ('pipeline', 'for ((i=0;i<200;i++)); do echo x | cat > /dev/null; done'),
    ('subshell', 'for ((i=0;i<300;i++)); do (x=1); done'),
    ('here-doc', 'for ((i=0;i<20000;i++)); do read -r x <<EOF\nline $i\nEOF\ndone'),
    ('here-string', 'for ((i=0;i<20000;i++)); do read -r x <<< "a b c"; done'),
    ('eval', 'for ((i=0;i<50000;i++)); do eval "x=$i"; done'),
    ('source', 'echo "y=1" > s.sh; for ((i=0;i<20000;i++)); do . ./s.sh; done'),
    ('glob', 'for ((i=0;i<200;i++)); do f=(../fx/tree/d1/*); done'),
    ('brace', 'for ((i=0;i<2000;i++)); do x=(a{1..50}b); done'),
    ('cd', 'mkdir -p s/d; for ((i=0;i<20000;i++)); do cd s/d; cd ../..; done'),
    ('pushd', 'mkdir -p s/d; for ((i=0;i<20000;i++)); do pushd s/d > /dev/null; popd > /dev/null; done'),
    ('getopts', 'p() { local OPTIND o; while getopts "ab:c" o; do :; done; }; for ((i=0;i<20000;i++)); do p -a -b x -c; done'),
    ('string ops', 's=; for ((i=0;i<20000;i++)); do s+="x"; done; for ((i=0;i<20000;i++)); do y=${s:i:5}; done'),
    ('arith expr', 'for ((i=0;i<100000;i++)); do x=$(( (i*7+3) % 11 << 2 )); done'),
    ('set -e funcs', 'set -e; f() { return 0; }; for ((i=0;i<100000;i++)); do f; done'),
    ('trap DEBUG off', 'h() { x=${FUNCNAME[0]}; }; for ((i=0;i<50000;i++)); do h; done'),
    ('type', 'for ((i=0;i<20000;i++)); do type -t ls > /dev/null; done'),
    ('command -v', 'for ((i=0;i<20000;i++)); do command -v sort > /dev/null; done'),
    ('export', 'for ((i=0;i<20000;i++)); do export V$((i%100))=$i; done'),
    ('IFS split', "s='a:b:c:d:e:f'; for ((i=0;i<50000;i++)); do IFS=: read -ra p <<< \"$s\"; done"),
]
for name, code in SHELL:
    W.append(dict(name='sh: ' + name, kind='shell', cmd=code))


# ---------------------------------------------------------------- fixtures
def make_fixtures(fx, msys_env, msys_bash):
    if os.path.exists(os.path.join(fx, '.done')):
        return
    shutil.rmtree(fx, ignore_errors=True)
    os.makedirs(fx)
    r = random.Random(42)
    letters = 'abcdefghijklmnopqrstuvwxyz'
    vocab = [''.join(r.choice(letters) for _ in range(r.randint(3, 9))) for _ in range(20000)]
    vocab += ['the', 'alpha', 'kab', 'needle']

    def w(name, text, mode='w'):
        with open(os.path.join(fx, name), mode, newline='' if 'b' not in mode else None) as f:
            f.write(text)

    lines = []
    for i in range(300000):
        lines.append('%s %s %d %s %.2f %s' % (r.choice(vocab), r.choice(vocab), r.randint(0, 99999), r.choice(vocab),
                                             r.random() * 1000, 'x%03x%s' % (r.randint(0, 4095), r.choice(['a1b', 'zz', 'q']))))
    w('big.txt', '\n'.join(lines) + '\n')
    w('mid.txt', '\n'.join(lines[:60000]) + '\n')
    w('small.txt', 'alpha x\nbeta y\ngamma z\n')
    w('words.txt', '\n'.join(r.choice(vocab) for _ in range(200000)) + '\n')
    w('nums.txt', '\n'.join(str(r.randint(0, 10**9)) for _ in range(200000)) + '\n')
    w('primes.txt', '\n'.join(str(r.randint(10**6, 10**9)) for _ in range(20000)) + '\n')
    w('sorted.txt', '\n'.join(sorted(r.choice(vocab[:5000]) for _ in range(200000))) + '\n')
    a = ['line %d %s %s' % (i, r.choice(vocab), r.choice(vocab)) for i in range(100000)]
    b = list(a)
    for _ in range(1000):
        k = r.randrange(len(b))
        op = r.random()
        if op < 0.4:
            b[k] = b[k] + ' changed'
        elif op < 0.7:
            b.insert(k, 'inserted %s' % r.choice(vocab))
        else:
            del b[k]
    w('a.txt', '\n'.join(a) + '\n')
    w('b.txt', '\n'.join(b) + '\n')
    keys = sorted(set(r.choice(vocab) for _ in range(30000)))
    w('s1.txt', '\n'.join('%s %d' % (k, i) for i, k in enumerate(keys) if r.random() < 0.7) + '\n')
    w('s2.txt', '\n'.join('%s %d' % (k, i) for i, k in enumerate(keys) if r.random() < 0.7) + '\n')
    w('tabs.txt', '\n'.join('\t'.join(l.split(' ')) for l in lines[:100000]) + '\n')
    w('spaces.txt', '\n'.join('        '.join(l.split(' ')) for l in lines[:100000]) + '\n')
    w('cols.txt', '\n'.join(lines[:30000]) + '\n')
    w('crlf.txt', '\r\n'.join(lines[:100000]) + '\r\n')
    w('pats.txt', '\n'.join(r.sample(vocab, 50)) + '\n')
    edges = []
    for i in range(1, 20000):
        for _ in range(2):
            edges.append('n%d n%d' % (r.randrange(i), i))
    w('graph.txt', '\n'.join(edges) + '\n')
    data = r.randbytes(16 << 20)
    w('bin.dat', data, 'wb')
    w('bin2.dat', data[:-1] + bytes([data[-1] ^ 1]), 'wb')
    w('bin1m.dat', data[:1 << 20], 'wb')
    tree = os.path.join(fx, 'tree')
    for d in range(50):
        sub = os.path.join(tree, 'd%d' % d, 'e%d' % (d % 7))
        os.makedirs(sub)
        for f in range(100):
            ext = r.choice(['.c', '.h', '.txt', '.o', ''])
            with open(os.path.join(sub if f % 2 else os.path.dirname(sub), 'f%d%s' % (f, ext)), 'w') as fh:
                fh.write('%s %s\n' % (r.choice(vocab), 'needle' if f % 13 == 0 else 'hay') * r.randint(1, 20))
    w('loop.m4', "define(`forloop', `pushdef(`$1', `$2')_forloop($@)popdef(`$1')')dnl\n"
                 "define(`_forloop', `$4`'ifelse($1, `$3', `', `define(`$1', incr($1))$0($@)')')dnl\n"
                 "forloop(`i', 1, 20000, `i eval(i*i) substr(`abcdefgh', eval(i%5), 3)\n')dnl\n")
    mk = ['all: ' + ' '.join('t%d' % i for i in range(300)), 'V := $(foreach x,$(shell seq 200),v$(x))']
    mk += ['t%d: ; @echo $@ $(words $(V))' % i for i in range(300)]
    w('Makefile', '\n'.join(mk) + '\n')
    # Inputs made with MSYS2's tools (untimed).
    prep = ('gzip -c big.txt > big.txt.gz && xz -c big.txt > big.txt.xz && bzip2 -c big.txt > big.txt.bz2 && '
            'zstd -q -c big.txt > big.txt.zst && tar cf t.tar tree && xz -c t.tar > t.tar.xz && base64 bin.dat > bin.b64; '
            'diff -u a.txt b.txt > ab.diff; true')
    subprocess.run([msys_bash, '--noprofile', '--norc', '-c', prep], cwd=fx, env=msys_env, check=True)
    open(os.path.join(fx, '.done'), 'w').close()


# ---------------------------------------------------------------- running
def script(wl):
    cmd = wl['cmd']
    if wl['kind'] == 'call':
        cmd = 'for ((i=0;i<%d;i++)); do %s; done > /dev/null 2>&1' % (LOOP, cmd)
    pre = wl.get('pre') or ':'
    # Names no workload uses.
    return '%s\nbench_s=$EPOCHREALTIME\n%s\nbench_st=$?\nbench_e=$EPOCHREALTIME\necho "@@ $bench_st $bench_s $bench_e"\n' % (pre, cmd)


def run_one(argv, env, run_dir, wl, timeout):
    shutil.rmtree(run_dir, ignore_errors=True)
    os.makedirs(run_dir)
    try:
        p = subprocess.run(argv + [script(wl)], cwd=run_dir, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
    except subprocess.TimeoutExpired:
        return None, None, None, 'timeout'
    line = [l for l in p.stdout.decode('utf-8', 'replace').splitlines() if l.startswith('@@ ')]
    if not line:
        return None, None, None, p.stderr.decode('utf-8', 'replace')[-300:]
    _, st, s, e = line[-1].split()
    us = (float(e.replace(',', '.')) - float(s.replace(',', '.'))) * 1e6
    out = os.path.join(run_dir, 'out')
    h = hashlib.sha256(open(out, 'rb').read()).hexdigest()[:12] if os.path.exists(out) else None
    return us, int(st), h, p.stderr.decode('utf-8', 'replace')[-300:]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--qpsh', required=True)
    ap.add_argument('--qbin', required=True)
    ap.add_argument('--msys', required=True)
    ap.add_argument('--extra')
    ap.add_argument('--work', required=True)
    ap.add_argument('--reps', type=int, default=3)
    ap.add_argument('--only')
    ap.add_argument('--out')
    ap.add_argument('--timeout', type=float, default=300)
    a = ap.parse_args()
    cores.keep()
    sysdir = os.path.join(os.environ.get('SystemRoot', r'C:\Windows'), 'System32')
    base = dict(os.environ)
    for k in ['BASH_ENV', 'ENV', 'CDPATH', 'GLOBIGNORE']:
        base.pop(k, None)
    q_env = dict(base, PATH=os.pathsep.join([a.qbin, sysdir, os.path.dirname(sysdir)]))
    msys_bin = os.path.join(a.msys, 'usr', 'bin')
    mpath = [msys_bin, sysdir, os.path.dirname(sysdir)]
    if a.extra:
        mpath.insert(0, a.extra)
    m_env = dict(base, PATH=os.pathsep.join(mpath), MSYSTEM='MSYS', CHERE_INVOKING='1')
    m_bash = os.path.join(msys_bin, 'bash.exe')
    fx = os.path.join(a.work, 'fx')
    print('fixtures...', flush=True)
    make_fixtures(fx, m_env, m_bash)
    shells = {'msys': ([m_bash, '--noprofile', '--norc', '-c'], m_env), 'qpsh': ([a.qpsh, '-c'], q_env)}
    only = set(a.only.split(',')) if a.only else None
    results = []
    for wl in W:
        if only and wl['name'] not in only:
            continue
        best = {}
        info = {}
        for rep in range(a.reps):
            order = ['msys', 'qpsh'] if rep % 2 == 0 else ['qpsh', 'msys']
            for sh in order:
                argv, env = shells[sh]
                us, st, h, err = run_one(argv, env, os.path.join(a.work, 'run-' + sh), wl, a.timeout)
                if us is None:
                    info[sh] = dict(error=err.strip())
                    continue
                if sh not in best or us < best[sh]:
                    best[sh] = us
                info.setdefault(sh, dict(status=st, hash=h, err=err.strip()))
        r = dict(name=wl['name'], kind=wl['kind'], **{sh + '_us': best.get(sh) for sh in shells})
        r['info'] = info
        if wl['kind'] == 'call':
            for sh in shells:
                if r[sh + '_us'] is not None:
                    r[sh + '_us'] /= LOOP
        flags = []
        if 'error' in info.get('qpsh', {}):
            flags.append('QPSH-ERROR')
        if 'error' in info.get('msys', {}):
            flags.append('msys-error')
        qi, mi = info.get('qpsh', {}), info.get('msys', {})
        if 'status' in qi and 'status' in mi and qi['status'] != mi['status']:
            flags.append('status %s/%s' % (mi['status'], qi['status']))
        if wl.get('cmp', True) and qi.get('hash') and mi.get('hash') and qi['hash'] != mi['hash']:
            flags.append('output differs')
        q, m = r['qpsh_us'], r['msys_us']
        if q is not None and m is not None and q > m:
            flags.append('SLOWER')
        r['flags'] = flags
        results.append(r)
        if a.out:
            with open(a.out, 'w', encoding='utf-8') as f:
                json.dump(results, f, indent=1)
        ratio = '%7.2fx' % (m / q) if q and m else '      -'
        fmt = lambda v: ('%10.0f' % v) if v is not None else '         -'
        print('%-28s %-5s %s %s %s  %s' % (wl['name'][:28], wl['kind'], fmt(m), fmt(q), ratio, ' '.join(flags)), flush=True)


if __name__ == '__main__':
    main()
