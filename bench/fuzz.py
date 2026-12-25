"""Random calls of a tool, answered by qpsh and by the reference.

    python -I bench/fuzz.py sort --ref ssh:USER@HOST [--count 1500] [--seed 1]
    python -I bench/fuzz.py sed --ref C:/msys64/usr/bin/bash.exe

The tools are sort, sed, grep and awk. bench/fuzzfiles.py is for tar and the
compressors.

Both run the same script over the same files; the exit status and a checksum
of what was written and said are compared (for grep and awk not the messages,
whose wording differs on purpose). A case is made from its seed alone,
so `--seed N --count 1` repeats one. Prefer a new coreutils as the reference:
MSYS2's is 8.32, whose sort -V and -h differ from today's. --show prints
what both said for each difference.
"""
import argparse, base64, io, os, random, shlex, subprocess, tarfile, tempfile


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


def regex(r, ext, delim, depth=0):
    """A regular expression as sed takes it, mostly a valid one."""
    esc = (lambda c: c) if ext else (lambda c: '\\' + c)
    out = ''
    for _ in range(r.randrange(1, 4)):
        kind = r.random()
        if kind < .45:
            atom = r.choice(['a', 'b', 'c', 'ab', ' ', '.', '\\.', '1', '-', '\\' + delim if delim not in '|,' else 'b'])
        elif kind < .65:
            atom = r.choice(['[ab]', '[^a]', '[a-c1]', f'[{delim}]', f'[^ {delim}]', '[[:alpha:]]', '[[:space:]b]', '[^[:alnum:]]', '[]a]', '[\\n]', '[\\t ]', '[.]', '[\\.]', '[*]', '[a-]'])
        elif kind < .8:
            atom = r.choice(['\\w', '\\W', '\\s', '\\S', '\\b', '\\B', '\\<', '\\>', '\\n', '\\t', '\\x61', '\\d98', '\\o143', "\\'", '\\`'])
        elif depth < 2:
            atom = esc('(') + regex(r, ext, delim, depth + 1) + esc(')')
            if r.random() < .3:
                atom += '\\1'
        else:
            atom = 'a'
        if r.random() < .35 and atom[-1] not in "bB<>`'":
            atom += r.choice(['*', '*', esc('+'), esc('?'), esc('{') + (r.choice(['2', '3']) if delim == ',' else r.choice(['2', '1,', '0,2', '1,3'])) + esc('}')])
        out += atom
    if depth == 0:
        out = r.choice(['', '', '', '^']) + out + r.choice(['', '', '', '$'])
    return out + (esc('|') + regex(r, ext, delim, depth + 1) if r.random() < .12 and depth < 2 and delim != '|' else '')


def sed(r):
    """Commands with addresses over a few lines."""
    pieces = [b'a', b'b', b'c', b'ab', b'abc', b' ', b'  ', b'.', b'/', b'\\', b'\t', b'1', b'12', b'-', b'*', b'[', b']', b',', b'|', b'A', b'x']
    if r.random() < .2:
        pieces.append(b'\xc3\xa9')  # rarely: GNU sed splits it where a match is empty
    lines = [b''.join(r.choices(pieces, k=r.randrange(9))) for _ in range(r.choice([0, 1, 3, 8, 8, 20]))]
    data = b'\n'.join(lines) + (b'\n' if lines and r.random() < .85 else b'')
    ext = r.random() < .5
    address = lambda: r.choice([str(r.randrange(1, 9)), '$', f'/{regex(r, ext, "/")}/' + r.choice(['', '', 'I']), f'\\,{regex(r, ext, ",")},', f'{r.randrange(3)}~{r.randrange(1, 4)}'])

    def command(depth=0):
        where = ''
        if r.random() < .4:
            where = address()
            if r.random() < .4:
                where += ',' + r.choice([address(), f'+{r.randrange(3)}', f'~{r.randrange(1, 4)}'])
            where += r.choice(['', '', '', '!', ' '])
        kind = r.random()
        if kind < .5:
            d = r.choice('///,|#')
            text = ''.join(r.choices(['x', '&', '\\&', '<', '>', '\\n', '\\t', ' ', '\\1', '\\0', '\\' + d, '\\U', '\\L', '\\u', '\\l', '\\E', '[]', '\\x41', '\\d66', '\\\n'], k=r.randrange(5)))
            return f's{d}{regex(r, ext, d)}{d}{text}{d}'.join([where, r.choice(['', '', 'g', 'g', 'p', '2', '2g', 'I', 'gI', 'M', 'gM', 'w /dev/stdout'])])
        if kind < .58:
            a, b = zip(*[(r.choice('abc 1A.'), r.choice(['x', 'y', 'B', '\\n', '\\\\', '\\/', '\\t'])) for _ in range(r.randrange(1, 4))])
            return f'{where}y/{"".join(a)}/{"".join(b)}/'
        if kind < .7:
            text = ''.join(r.choices(['text', ' ', '\\t', 'a', '\\\\', '\\\nmore', '&', ';', '}'], k=r.randrange(1, 5)))
            return where + r.choice('aic') + r.choice(['\\\n', '\\\n', ' ', '']) + text
        if kind < .75 and depth < 2:
            return where + '{' + '\n'.join(command(depth + 1) for _ in range(r.randrange(1, 3))) + '\n}'
        if kind < .8:
            return where + r.choice(['N;P;D', '$!N;P;D', '1h;1!H;$!d;x', '1!G;h;$!d', 'N;N;s/\\n/+/g'])
        return where + r.choice(['p', 'd', '=', 'n', 'N', 'h', 'H', 'g', 'G', 'x', 'P', 'l', 'l 8', 'q', 'q5', 'Q', 'z', 'F', 'b', 't', 'T', 'be\n:e'])

    script = '\n'.join(command() for _ in range(r.randrange(1, 4)))
    letters = ['-n', '-s', '-z', '-u']
    if 'stdout' in script:  # GNU sed glues what w writes to an unfinished line
        letters.remove('-z')
        data += b'\n' * (not data.endswith(b'\n'))
    return data, [o for o in letters if r.random() < .1] + (['-E'] if ext else []) + [script], []


def lines_of(r, pieces, counts):
    lines = [b''.join(r.choices(pieces, k=r.randrange(9))) for _ in range(r.choice(counts))]
    return b'\n'.join(lines) + (b'\n' if lines and r.random() < .85 else b'')


def grep(r):
    """Patterns and options over a few lines."""
    pieces = [b'a', b'b', b'c', b'ab', b'abc', b'aa', b' ', b'.', b'/', b'\\', b'\t', b'1', b'12', b'-', b'*', b'[', b']', b',', b'A', b'B', b'_', b'x', b'\xc3\xa9', b'\xc3\x89']
    if r.random() < .05:
        pieces.append(b'\0')
    data = lines_of(r, pieces, [0, 1, 3, 8, 20, 200])
    kind = r.choice(['', '', '-E', '-E', '-F'])
    fixed = lambda: ''.join(r.choices(['a', 'b', 'ab', 'A', ' ', '.', '*', '1', '\\', '[', '\u00e9', '-'], k=r.randrange(1, 4)))
    pattern = lambda: fixed() if kind == '-F' or r.random() < .1 else regex(r, kind == '-E', '/')
    opts = [kind] if kind else []
    opts += [o for o in ('-i', '-v', '-c', '-n', '-o', '-w', '-x', '-b', '-H', '-h', '-z', '-a', '-s', '-q', '-l', '-L', '-T', '-y', '-U') if r.random() < .09]
    for o in ('-A', '-B', '-C', '-m'):
        if r.random() < .1:
            opts.append(o + str(r.randrange(4)))
    if r.random() < .1:
        opts.append('--color=always')
    for _ in range(r.choice([1, 1, 1, 2, 3])):
        opts += ['-e', pattern() if r.random() < .95 else '']
    return data, opts, []


def awk(r):
    """Programs from a small grammar; every loop in them ends."""
    pieces = [b'a', b'b', b'ab', b'abc', b' ', b' ', b'  ', b'\t', b'1', b'12', b'3.5', b'-2', b'0x1f', b'1e3', b'+4', b',', b':', b'A', b'.', b'\xc3\xa9', b'007']
    data = lines_of(r, pieces, [0, 1, 3, 8, 8])
    names = ['x', 'y', 's', 'n']

    def number(d):
        k = r.random()
        if k < .4 or d > 3:
            return r.choice(['0', '1', '2', '3', '10', '0.5', '1e3', '.25', 'NF', 'NR', 'x', 'y', '100000000000', '1e300', '017'])
        if k < .7:
            op = r.choice('+-*/%^')
            right = number(d + 1) if op in '+-*^' else r.choice(['2', '3', '0.5', '7', 'NR', 'y'])  # 1/0 doesn't parse
            return f'({number(d + 1)} {op} {right})' if r.random() < .8 else f'(-{number(d + 1)})'
        if k < .8:
            return f'int({value(d + 1)})'
        if k < .9:
            return f'length({value(d + 1)})'
        return r.choice([f'index({value(d + 1)}, {value(d + 1)})', f'({value(d + 1)} {r.choice(["<", "<=", "==", "!=", ">", ">="])} {value(d + 1)})',
                         f'({value(d + 1)} ~ {rx()})', f'(!{value(d + 1)})', f'match({value(d + 1)}, {rx()})', f'split({value(d + 1)}, a, {r.choice([rx(), chr(34) + "," + chr(34), chr(34) + " " + chr(34)])})',
                         f'({number(d + 1)} && {number(d + 1)})', f'({number(d + 1)} || {number(d + 1)})', f'(x{r.choice(["++", "--"])})', f'({r.choice(["++", "--"])}y)',
                         f'({value(d + 1)} in a)', f'sqrt({number(d + 1)} ^ 2)', f'strtonum({value(d + 1)})', f'f({number(d + 1)}, {number(d + 1)})'])

    def text(d):
        k = r.random()
        if k < .4 or d > 3:
            return r.choice(['$0', '$1', '$2', '$NF', '$(NF-1)' if r.random() < .1 else '$3', '"a"', '"b c"', '""', '"1"', '" 12 "', '"1e2x"', '"\\t"', '"A\\/b"', '"\\x41"', '"\\101"', 's', 'n', 'FS', 'a[1]', 'a["k"]'])
        if k < .55:
            return f'({value(d + 1)} {value(d + 1)})'
        if k < .7:
            return f'substr({value(d + 1)}, {number(d + 1)}' + (f', {number(d + 1)})' if r.random() < .6 else ')')
        if k < .8:
            return f'{r.choice(["toupper", "tolower"])}({value(d + 1)})'
        if k < .9:
            f = ''.join(r.choices(['%d', '%5d', '%-5d|', '%05d', '%+d', '%x', '%o', '%.3f', '%8.2f', '%e', '%.0f', '%g', '%G', '%s', '%5s', '%-5s|', '%.2s', '%c', '%%', ' ', 'z', '%i', '%.4d', '%u'], k=r.randrange(1, 4)))
            return f'sprintf("{f}"' + ''.join(f', {value(d + 1)}' for _ in range(sum(p[0] == '%' and p != '%%' for p in split_format(f)))) + ')'
        return r.choice([f'({number(d + 1)} ? {value(d + 1)} : {value(d + 1)})', f'gensub({rx()}, "<\\\\0>", {r.choice(["1", "2", chr(34) + "g" + chr(34)])}, {value(d + 1)})', f'(s = {value(d + 1)})', f'($1 = {value(d + 1)})', f'(NF = {r.randrange(5)})' if r.random() < .3 else '$0'])

    def split_format(f):
        out, i = [], 0
        while i < len(f):
            if f[i] != '%':
                i += 1
                continue
            j = i + 1
            while f[j] in '0123456789.+-#':
                j += 1
            out.append(f[i:j + 1])
            i = j + 1
        return out

    value = lambda d=0: number(d) if r.random() < .45 else text(d)

    def rx():
        return '/' + regex(r, True, '/').replace('\\d98', 'b').replace('\\n', 'n').replace('\\x61', 'a').replace('\\o143', 'c').replace('\\1', '') + '/'

    def statement(d=0):
        k = r.random()
        if k < .4:
            return 'print ' + ', '.join(value() for _ in range(r.randrange(1, 4)))
        if k < .5:
            return f'{r.choice(names)} {r.choice(["=", "=", "+=", "-=", "*="])} {value()}'
        if k < .58:
            return f'{r.choice(["sub", "gsub"])}({rx()}, {r.choice([chr(34) + "<&>" + chr(34), chr(34) + "[" + chr(92) * 2 + "&]" + chr(34), chr(34) * 2, value(2)])}' + r.choice([')', ', $2)', ', s)'])
        if k < .66:
            return f'a[{value(2)}] {r.choice(["=", "+="])} {value()}'
        if k < .74 and d < 2:
            return f'if ({value()}) {{ {statement(d + 1)} }}' + (f' else {{ {statement(d + 1)} }}' if r.random() < .5 else '')
        if k < .8 and d < 2:
            return f'for (i{d} = 0; i{d} < {r.randrange(1, 4)}; i{d}++) {{ {statement(d + 1)}{r.choice(["", "", "; if (i" + str(d) + " == 1) continue", "; break"])} }}'
        if k < .84:
            return f'printf "%s|%s\\n", {value()}, {value()}'
        if k < .88:
            return r.choice(['$3 = "new"; print', '$5 = "x"; print; print NF', 'NF = 2; print', '$0 = "p q r"; print $2, NF', 'delete a[1]', 'delete a', 'n = 0; for (k in a) n++; print n'])
        if k < .92:
            return r.choice([f'OFS = {r.choice([chr(34) + "-" + chr(34), chr(34) * 2])}', 'FS = ","', 'ORS = "|\\n"', 'CONVFMT = "%.2g"', 'OFMT = "%.3g"', 'SUBSEP = ":"', 'FS = "[ab]+"', 'IGNORECASE = 1' if r.random() < .2 else 'FS = "\\t"'])
        if k < .95:
            return r.choice(['next', 'exit', f'exit {r.randrange(4)}', 'getline; print', 'getline z; print z', 'nextfile'])
        return f'print {value()} > "/dev/stdout"'

    def rule():
        k = r.random()
        body = '{ ' + '; '.join(statement() for _ in range(r.randrange(1, 4))) + ' }'
        if k < .15:
            return 'BEGIN ' + body.replace('nextfile', 'x = 1').replace('next', 'x = 1')
        if k < .3:
            return 'END ' + body.replace('nextfile', 'x = 1').replace('next', 'x = 1')
        return r.choice(['', '', rx() + ' ', f'{value()} ', f'NR == {r.randrange(1, 4)}, {rx()} ', 'NR % 2 ', f'$1 ~ {rx()} ']) + body

    program = '\n'.join(rule() for _ in range(r.randrange(1, 4))) + '\nfunction f(p, q) { if (p > q) return p; if (p == 0) return; return p q }'
    opts = r.choice([[], [], [], ['-F,'], ['-F:'], ['-F[ab]'], ['-F\\t'], ['-v', 's=q\\tr'], ['-v', 'x=012']])
    return data, opts + [program], []


TOOLS = {'sort': sort, 'sed': sed, 'grep': grep, 'awk': awk}

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('tool', choices=TOOLS)
a.add_argument('--ref', required=True, help='bash.exe, or ssh:USER@HOST')
a.add_argument('--qpsh', default='target/release/qpsh.exe')
a.add_argument('--count', type=int, default=1500)
a.add_argument('--seed', type=int, default=1)
a.add_argument('--show', action='store_true')
a = a.parse_args()

with tempfile.TemporaryDirectory(prefix='fuzz') as d:
    calls = {}
    scripts = {'ref': 'export LC_ALL=en_US.UTF-8\n', 'qpsh': 'export LC_ALL=en_US.UTF-8\n'}
    for seed in range(a.seed, a.seed + a.count):
        data, opts, ours = TOOLS[a.tool](random.Random(seed))
        calls[str(seed)] = shlex.join([a.tool] + opts)
        with open(f'{d}/{seed}', 'wb') as f:
            f.write(data)
        for who, extra in (('ref', []), ('qpsh', ours)):
            call = shlex.join(['timeout', '3', a.tool] + extra + opts + [str(seed)])
            shown = 'head -c 3000 | base64 -w0' if a.show else 'cksum'
            if a.tool in ('grep', 'awk'):
                scripts[who] += f'{call} > out 2>/dev/null; echo "{seed} $? $({shown} < out)"\n'
            else:  # some sed scripts never end: no file for those
                scripts[who] += f'c=$( {{ {call}; echo "$?" > status; }} 2>&1 | {shown}); echo "{seed} $(cat status) $c"\n'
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
if a.show:
    text = lambda v: v and v.split(' ', 1)[0] + ' ' + repr(base64.b64decode(v.split(' ', 1)[1]))
    ref, got = ({s: text(v) for s, v in t.items()} for t in (ref, got))
for s in bad[:20]:
    print(f'seed {s}: {calls[s]}\n  reference {ref.get(s)}\n  qpsh      {got.get(s)}')
print(f'{len(calls)} calls, {len(bad)} different ({sum(not r.startswith("0 ") for r in ref.values())} refused by the reference)')
raise SystemExit(bool(bad))
