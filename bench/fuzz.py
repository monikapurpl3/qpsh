"""Random calls of a tool, answered by qpsh and by the reference.

    python -I bench/fuzz.py sort --ref ssh:USER@HOST [--count 1500] [--seed 1]
    python -I bench/fuzz.py sed --ref C:/msys64/usr/bin/bash.exe

The tools are sort, sed, grep and awk; `shell` runs random scripts in bash.
bench/fuzzfiles.py is for tar and the compressors.

Both run the same script over the same files; the exit status and a checksum
of what was written and said are compared (for grep and awk not the messages,
whose wording differs on purpose). A case is made from its seed alone,
so `--seed N --count 1` repeats one. Prefer a new coreutils as the reference:
MSYS2's is 8.32, whose sort -V and -h differ from today's. --show prints
what both said for each difference.
"""
import argparse, base64, io, os, random, re, shlex, subprocess, tarfile, tempfile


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


def getopt(r):
    """Its own options, wrong ones too, and command lines that may fit them."""
    letters = 'abcxW'
    short = ''.join(c + r.choice(['', '', ':', '::']) for c in letters if r.random() < .6)
    if r.random() < .3:
        short = r.choice(['+', '-', ':', '+:', '-:', 'W;', '::', ' ']) + short
    names = ['foo', 'fox', 'foobar', 'bar', 'b', 'a', 'baz-2', 'x_y', 'long']
    longs = [n + r.choice(['', '', ':', '::']) for n in names if r.random() < .5]
    word = lambda: ''.join(r.choices(['a', 'b', 'x', ' ', "'", '"', '\\', '!', '$', '\t', '\n', '=', '-', '\u00e9', '*', '#'], k=r.randrange(4)))
    def param():
        k = r.random()
        if k < .4:
            return '-' + ''.join(r.choices(letters + 'z', k=r.randrange(1, 4))) + r.choice(['', '', '', '=', '=v', word()])
        if k < .7:
            n = r.choice(names + ['nope'])
            return r.choice(['--', '--', '--', '-']) + n[:r.randrange(1, len(n) + 1)] + r.choice(['', '', '=', '=v', '=' + word()])
        return r.choice(['--', '-', '', 'word', word(), word()])
    params = [param() for _ in range(r.randrange(6))]
    env = [e for e in ('POSIXLY_CORRECT=1', 'GETOPT_COMPATIBLE=1') if r.random() < .08]
    if r.random() < .15:
        return b'', env + ['getopt', short] + params, []
    own = [o for o in (['-a'], ['--alt'], ['-u'], ['-q'], ['-Q'], ['-n', 'prog x'], ['--name=p'], ['-s', r.choice(['sh', 'bash', 'csh', 'tcsh', 'ksh'])], ['--unq'], ['-T'], ['--qu'], ['-z']) if r.random() < (.02 if o[0] in ('-T', '--qu', '-z') else .12)]
    if r.random() < .9:
        own.append(r.choice([['-o', short], ['--options=' + short], ['-o' + short]]) if r.random() < .9 else ['--opt'])
    while longs:
        own.append([r.choice(['-l', '--long', '--longoptions']), r.choice([',', ',', ' ', ',,']).join(longs[:3])])
        longs = longs[3:]
    r.shuffle(own)
    return b'', env + ['getopt'] + sum(own, []) + ['--'] * (r.random() < .95) + params, []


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


def shell(r):
    """A script that works on a few variables, arrays and files."""
    pick = r.choice
    some = lambda f, low, high, sep=' ': sep.join(f() for _ in range(r.randrange(low, high)))
    names = ['a', 'b', 'c', 'n']
    value = lambda: pick(["''", 'x', "'x y'", "' lead  trail '", "'*'", "'x*y'", 'a:b::c', "\"it's\"", "'a\"b'", "'back\\slash'", "'$a'", '12', '-3', '010', 'abcabc', 'a/b/c.tar.gz', "$'two\\nlines'", "$'\\ttab'", "'[x]'", "'{a,b}'", "'~'", '%s', '-n', 'AbC', "'a  b'", "'a,b;c'", "'\\'", "'?.txt'", 'aXbXc', "'(x)'", "' '", '0', '5', "'1 2 3'"])
    literal = lambda: pick(['x', 'y', 'ab', '1', '-', '.', 'x/', ':', ',', '=', '%', 'é', 'A', '_', '@', '+', '\\ ', '\\$', '\\\\', '\\*', '\\"', "\\'", '\\x', 'x#', '!', ']', '^'])

    def number(d=0):
        k = r.random()
        if k < .4 or d > 2:
            return pick(['0', '1', '2', '3', '7', '10', '-1', '0x1F', '010', '2#101', 'n', 'n', 'i', 'arr[1]', 'arr[n]', '$n', '${#a}', '${#arr[@]}', 'sp[3]', 'map[k]'])
        if k < .75:
            return f'{number(d + 1)}{pick([" ", ""])}{pick(["+", "-", "*", "/", "%", "**", "<<", ">>", "<", ">", "<=", ">=", "==", "!=", "&", "|", "^", "&&", "||", ","])} {number(d + 1)}'
        if k < .85:
            return pick([f'({number(d + 1)})', f'!{number(d + 1)}', f'~{number(d + 1)}', f'- {number(d + 1)}'])
        if k < .93:
            return f'{pick(["n", "i", "arr[1]", "sp[i]", "map[k]"])} {pick(["=", "+=", "-=", "*=", "/=", "%=", "<<=", "|="])} {number(d + 1)}'
        return pick([f'{number(d + 1)} ? {number(d + 1)} : {number(d + 1)}', 'n++', 'i--', '++n', '--i', 'arr[1]++', 'arr[i++]', 'map[k]++'])

    def pattern(d=0):
        out = ''
        for _ in range(r.randrange(1, 4)):
            out += pick(['*', '*', '?', 'a', 'b', 'x', 'c', ' ' if d else 'X', '[abc]', '[!a]', '[^x]', '[a-c]', '[[:alpha:]]', '[[:space:][:digit:]]', '[]x]', '\\*', '"*"', "'x'", '\\\\', '"$a"', '$b', '.', 'B'] + [] * d + ['[x', '/'] * (not d))
            if ext and r.random() < .15 and d < 2:
                out += f'{pick("@?*+!")}({pattern(d + 1)}{pick(["", "|" + pattern(d + 1)])})'
        return out

    def param(quoted, d=0):
        """${...} with an operator."""
        v = pick(['a', 'b', 'c', 'n', 'none', 'arr[1]', 'arr[@]', 'arr[*]', 'sp[@]', 'sp[3]', 'map[k]', "map[two words]", 'map[$b]', '1', '2', '@', '*', '#', '?', 'arr', 'arr[-1]', 'arr[n]'])
        inside = lambda: ''.join(piece(d + 1) for _ in range(r.randrange(0, 3)))
        k = r.random()
        if k < .16:
            return '${' + v + '}'
        if k < .24:
            return '${#' + v + '}'
        if k < .44:
            return '${' + v + pick([':', '']) + pick(['-', '+', '=' if v in ('a', 'b', 'c', 'none', 'arr[1]') else '-', '-', '+']) + (dquoted(d + 1) if quoted else inside()) + '}'
        if k < .6:
            return '${' + v + pick(['#', '##', '%', '%%']) + pattern() + '}'
        if k < .74:
            return '${' + v + pick(['/', '//', '/#', '/%']) + pattern() + pick(['', '/', '/' + pick(['X', '&', '[&]', '\\&', '"$b"', '$a', "'q'", '\\/', 'x y'])]) + '}'
        if k < .86:
            return '${' + v + ':' + pick(['0', '1', '2', ' -2', '(-1)', 'n', '1+1', '$n', ' -1']) + pick(['', '', ':1', ':2', ':-1', ':n', ':0']) + '}'
        if k < .92 and v not in ('#', '?', '#@'):
            return '${' + v + pick(['^', '^^', ',', ',,', '^^[a-m]', ',,[A-M]', '^?']) + '}'
        if k < .97:
            return '${' + v + '@' + pick(['Q', 'U', 'u', 'L', 'E', 'A', 'a', 'K', 'k']) + '}'
        return pick(['${!ref}', '${!arr[@]}', '${!sp[@]}', '${!a@}', '${!none-unset}', '${!arr[*]}'])

    def dquoted(d=0):
        # ("$*$@" splits what $* joins.)
        while True:
            out = quoted(d)
            if not (re.search(r'\$@|{@|\[@', out) and re.search(r'\$\*|{\*|\[\*', out)):
                return out

    def quoted(d):
        out = ''
        for _ in range(r.randrange(0, 4)):
            out += pick([lambda: pick(['x', ' ', 'a b', "'", '*', '\\$', '\\\\', '\\"', '\\x', '~', '{a,b}', '#', '\\`', ';', '|', 'é', '  ', '[x]']), lambda: '$' + pick(['a', 'b', 'c', 'n', '1', '#', '?', '@', '*', '2', 'none']), lambda: param(True, d) if d < 3 else 'z', lambda: param(True, d) if d < 3 else 'z', lambda: f'$(({number(1)}))', lambda: command(d)])()
        return out

    def command(d):
        if d > 1:
            return 'q'
        c = pick([lambda: f'echo {some(lambda: word(d + 1), 0, 3)}', lambda: f"printf '%s\\n' {some(lambda: word(d + 1), 0, 3)}", lambda: 'f ' + word(d + 1), lambda: f'echo "{dquoted(d + 1)}"', lambda: 'false', lambda: 'printf "a\\n\\n"', lambda: 'cat <<< ' + word(d + 1)])()
        c = c.rstrip(' ') if not c.endswith('\\ ') else c
        return f'$({c})' if r.random() < .85 or re.search(r'''[`\\{#'"]''', c) else f'`{c}`'

    def piece(d=0):
        k = r.random()
        if k < .3 or d > 3:
            return literal()
        if k < .42:
            return "'" + pick(['', ' ', 'x y', '*', '$a', '\\', '"', '`', 'a\\nb', '#', '{1,2}', '~']) + "'"
        if k < .6:
            return '"' + dquoted(d) + '"'
        if k < .7:
            return '$' + pick(['a', 'b', 'c', 'n', '1', '2', '@', '*', '#', '?', 'none'])
        if k < .86:
            return param(False, d)
        if k < .89:
            return f'$(({number(1)}))'
        if k < .93:
            return command(d)
        if k < .96:
            return "$'" + pick(['\\n', '\\t', "\\'", '\\x41', '\\101', '\\\\', '\\u00e9', 'a b', '\\e', '\\q']) + "'"
        return pick(['{a,b}', '{1..3}', '{a..c}', '{x,"y z"}', '{3..1}', '{01..03}', '{a}', '{,z}', '{1..6..2}', '{b,{c,d}}', '*', '*.txt', '?', '[a-c]*', '~/', '{${a},${b}}', 'dir/*', '*/'])

    # ($b{1..3} is $b1 $b2 $b3 in bash.)
    word = lambda d=0: re.sub(r'\$(\w+)(?=\{)', r'${\1}', ''.join(piece(d) for _ in range(r.randrange(1, 4))))
    show = lambda: 'p ' + some(word, 1, 4)

    def condition(d=0):
        k = r.random()
        if k < .3:
            return f'{word(1)} {pick(["==", "!=", "=", "=="])} {pattern()}'
        if k < .4:
            return f'{word(1)} {pick(["<", ">"])} {word(1)}'
        if k < .5:
            return f'{pick(["n", "$n", "3", "arr[1]", "$((n+1))"])} {pick(["-eq", "-ne", "-lt", "-le", "-gt", "-ge"])} {pick(["5", "n", "0", "i+1"])}'
        if k < .62:
            return f'{word(1)} =~ ' + pick(['^a', 'b$', '[0-9]+', '(a|b)(c?)', '^$', '$a', '"$a"', 'x*y', '^[^a]*$', '\\.', '(.)(.)', 'a.c', '^(-?[0-9]+)$'])
        if k < .75:
            return pick(['-z', '-n']) + ' ' + word(1)
        if k < .85:
            return pick(['-f a.txt', '-d dir', '-e none', '-v a', '-v none', '-v arr[1]', '-v sp[1]', '-v map[k]', '-s a.txt', '-r a.txt', '-o noglob', 'a.txt -ef a.txt'])
        if d < 2:
            return pick([f'! {condition(d + 1)}', f'( {condition(d + 1)} )', f'{condition(d + 1)} && {condition(d + 1)}', f'{condition(d + 1)} || {condition(d + 1)}'])
        return '-n x'

    def group(d):
        return '; '.join(statement(d + 1) for _ in range(r.randrange(1, 3)))

    def statement(d=0):
        k = r.random()
        if k < .3 or d > 2:
            return show()
        if k < .36:
            v = pick(names)
            return pick([f'{v}={word()}; p "${v}"', f'{v}+={word()}; p "${v}"', f'{v}={word()} f {word()}; p "${v}"', f'declare {v}={word()}; declare -p {v}', f'export {v}; declare -p {v}', f'unset {v}; p "${{{v}-gone}}"', f'local {v}=1', f'readonly r{v}={word()}; r{v}=2; echo after'])
        if k < .44:
            return pick([f'arr=({some(word, 0, 4)}); declare -p arr', f'arr+=({some(word, 0, 3)}); declare -p arr', f'arr[{pick(["0", "n", "9", "-1", "1+1", "$n"])}]={word()}; declare -p arr', f'sp=([{number(3)}]={word()} {word()}); declare -p sp', f'unset "arr[{pick(["0", "1", "-1", "n"])}]"; p "${{arr[@]}}"', f'map[{pick(["k", "z", "two words", "$b", "$n"])}]={word()}; for i in k z "two words" "$b" "$n"; do p "${{map[$i]}}"; done', f'map=([k]={word()}); declare -p map', f'p "${{#arr[@]}}" "${{!arr[@]}}" "${{!sp[@]}}"', 'arr=("${arr[@]:1}"); declare -p arr', 'arr=(); p "${arr[@]}" "${arr[*]}" "${#arr[@]}"', 'b=${arr[*]}; p "$b"', 'b=$@; p "$b"', 'b=$*; p "$b"', 'b="$*"; p "$b"'])
        if k < .52:
            return pick([f'(({number()})); p $? $n $i', f'p $(({number()})) $n', f'let "{number()}" {pick(["", "n+=1"])}; p $? $n', f'p "$[{number(1)}]"', f'for ((i=0; i<{pick("123")}; i++)); do {group(d)}; done', f'while ((i++ < 2)); do {group(d)}; done', 'declare -i n; n=3+4; n+=2; p $n'])
        if k < .6:
            return f'case {word(1)} in {pattern()}) {group(d)};; {pick(["", pattern() + "|" + pattern() + ") echo two;&", "(" + pattern() + ") echo three;;&"])} {pick(["*) echo other;;", ""])} esac'
        if k < .68:
            return pick([f'if [[ {condition()} ]]; then echo yes; else echo no $?; fi', f'[[ {condition()} ]]; p $? "${{BASH_REMATCH[@]}}"', f'[ {word()} = {word()} ]; p $?', f'[ "$a" {pick(["=", "!=", "\\<", "\\>", "-eq", "-lt", "-nt", "-a", "-o"])} "$b" ]; p $?', f'test {some(word, 0, 5)}; p $?', f'[ {pick(["-n", "-z", "!", "-f"])} "$a" ] && echo t || echo f'])
        if k < .74:
            return f'for v in {some(word, 0, 3)}; do {pick(["p $v", group(d), "[[ $v == x ]] && continue; p $v", "p $v; break"])}; done'
        if k < .8:
            v = pick(['x y', 'x y z', 'arr', '', 'x', 'x _ y'])
            opts = pick(['', '-r ', '-r ', '-n 3 ', '-d : ', '-N 2 ', '-rd "" '])
            read = f'read {opts}-a arr; declare -p arr' if v == 'arr' else f'read {opts}{v}; p $? "$x" "$y" "$z" "$REPLY"'
            return pick([f'{{ {read}; }} <<< {word()}', f'x= y= z=; {{ {read}; }} <<< "$a"', f'x= y= z=; {pick(["IFS=:", "IFS=", "IFS=", "IFS=,X", "IFS=x"])} {read.split(";")[0]} <<< {word()}; p "$x" "$y" "$z"', f'while read -r x y; do p "$x" "$y"; done <<< {word()}', f'mapfile {pick(["-t ", "", "-n 1 ", "-t -s 1 ", "-t -O 2 "])}arr <<< {word()}; declare -p arr', f'printf "%s\\n" {word()} {word()} | while IFS= read -r x; do p "$x"; done'])
        if k < .86 and not d:
            quote = pick(["E", "'E'", 'E', '"E"'])
            return f'{{ cat; }} <<{quote}\n{dquoted().replace(chr(10), " ")}\n{pick(["line $a", "${a}x", "`echo q`", "\\\\$a", "a\\\\", "$((1+1))", "$(echo \'in )\')"])}\nE\n'
        if k < .91:
            f = pick(['%s|', '%q ', '%d,', '%5s|', '%-5s|', '%05d ', '%x', '%b|', '%c', '%.2s|', '%%', '%s %s\\n', '%*s|', '%i', '%o ', '%+d ', '%.3f', '%e', '%g ', '\\x41\\t', "\\'", '\\101', '%u', '%(%Y)T', '%-*d|', '%#x ', '%X', '%s\\c', 'a\\0b' if r.random() < .1 else 'z'])
            return f"printf '{f}{pick(['', ' ', '-%s-'])}' {some(word, 0, 4)}; echo \" $?\""
        if k < .95:
            return pick([f'( {group(d)} ); p $? "$a"', f'{{ {group(d)}; }} 2>&1 | cat; p "${{PIPESTATUS[@]}}"', f'set -- {some(word, 0, 4)}; p $# "$@"', f'shift {pick(["", "1", "2", "9"])}; p $? "$@"', f'g() {{ local a={word()}; {group(d)}; return 3; }}; g {some(word, 0, 3)}; p $? "$a"', f'eval {word()}; p $?', f"eval 'p {some(word, 1, 3).replace(chr(39), '')}'", f'h() {{ {group(d)}; }}; declare -f h', f'! {show()}; p $?', f'{show()} && false || echo or', f'p > out {word()}; cat out', f'cat <(p {word()})', f'declare -n nr={pick(names + ["arr"])}; nr={word()}; p "$nr"; unset -n nr', f'until [[ $((++i)) -gt 2 ]]; do {group(d)}; done'])
        return pick(['set -u', 'set +u', 'set -f', 'set +f', 'IFS=:', 'IFS=', 'unset IFS', "IFS=' x'", "IFS=$' \\t\\n'", 'shopt -s nullglob', 'shopt -s nocasematch', 'shopt -s dotglob', 'set -e', 'set +e', 'set -x', 'set +x', 'trap "echo bye $?" EXIT', "trap 'echo err $?' ERR", 'set -o pipefail', 'shopt -s nocaseglob', 'false', 'true', 'cd dir', 'set -o posix' if r.random() < .3 else ':'])

    ext = r.random() < .5
    lines = ['p() { printf "<%s>" "$@"; echo; }', 'f() { echo "f:$#:$1:$a"; return 2; }', 'mkdir w$$; cd w$$; mkdir dir; echo A > a.txt; : > b.txt; : > dir/c.txt; : > .hid; : > "s p"',
             f'a={value()} b={value()} c={value()} n={pick(["0", "1", "2", "5"])} i=1 ref={pick(names)}', f'arr=({value()} {value()} {value()})', f'sp=([3]={value()} [7]={value()})',
             f'declare -A map=([k]={pick(["1", "x", "7"])}); map["two words"]={value()}', f'set -- {value()} {value()} {value()}'] + (['shopt -s extglob'] if ext else [])
    lines += [statement() for _ in range(r.randrange(1, 4))]
    return '\n'.join(lines + ['echo "end $?"', '']).encode(), [], []


TOOLS = {'sort': sort, 'sed': sed, 'grep': grep, 'awk': awk, 'shell': shell, 'getopt': getopt}

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('tool', choices=TOOLS)
a.add_argument('--ref', required=True, help='bash.exe, or ssh:USER@HOST; none: only see whether qpsh survives (a build of bench/asan.sh stops at the first wrong access to memory)')
a.add_argument('--qpsh', default='target/release/qpsh.exe')
a.add_argument('--count', type=int, default=1500)
a.add_argument('--seed', type=int, default=1)
a.add_argument('--show', action='store_true')
a.add_argument('--limit', type=int, default=20, help='how many differences to print')
a = a.parse_args()

with tempfile.TemporaryDirectory(prefix='fuzz') as d:
    calls = {}
    # (qpsh sorts by bytes, whatever the language.)
    env = {'shell': 'LANG=en_US.UTF-8 LC_COLLATE=C HOME=/home/x', 'sort': 'LC_ALL=C'}.get(a.tool, 'LC_ALL=en_US.UTF-8')
    scripts = {who: f'export {env}\n' for who in ('ref', 'qpsh')}
    for seed in range(a.seed, a.seed + a.count):
        data, opts, ours = TOOLS[a.tool](random.Random(seed))
        # (getopt with variables, and a last parameter.)
        tool = {'shell': 'bash', 'getopt': 'env'}.get(a.tool, a.tool)
        calls[str(seed)] = shlex.join([tool] + opts + [str(seed)] * (a.tool == 'shell'))
        if a.show and a.tool == 'shell':
            calls[str(seed)] += '\n' + data.decode()
        with open(f'{d}/{seed}', 'wb') as f:
            f.write(data)
        for who, extra in (('ref', []), ('qpsh', ours)):
            call = shlex.join(['timeout', '3' if a.ref != 'none' else '30', tool] + extra + opts + [str(seed)])
            shown = 'head -c 3000 | base64 -w0' if a.show else 'cksum'
            if a.tool in ('grep', 'awk'):
                scripts[who] += f'{call} > out 2>/dev/null; echo "{seed} $? $({shown} < out)"\n'
            else:  # some sed scripts never end: no file for those
                scripts[who] += f'c=$( {{ {call}; echo "$?" > status; }} 2>&1 | {shown}); echo "{seed} $(cat status) $c"\n'
    for who, text in scripts.items():
        with open(f'{d}/{who}.sh', 'w', newline='\n') as f:
            f.write(text)
    if a.ref == 'none':
        with open(f'{d}/stderr', 'wb') as err:
            p = subprocess.run([os.path.abspath(a.qpsh), 'qpsh.sh'], cwd=d, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=err)
        done = len(p.stdout.splitlines())
        said = open(f'{d}/stderr', 'rb').read()
        if done == len(calls) and p.returncode == 0:
            print(f'{done} calls, qpsh is alive')
        else:
            print(f'qpsh ended with {p.returncode} at seed {a.seed + done}: {calls.get(str(a.seed + done))}')
            print(said[max(0, said.find(b'==ERROR')):][:3000].decode(errors='replace'))
        raise SystemExit(p.returncode != 0)
    ours = subprocess.Popen([os.path.abspath(a.qpsh), 'qpsh.sh'], cwd=d, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if a.ref.startswith('ssh:'):
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode='w:gz', compresslevel=1) as t:
            for name in list(calls) + ['ref.sh']:
                t.add(f'{d}/{name}', name)
        run = 'd=$(mktemp -d) && cd "$d" && tar xz && bash ref.sh; cd / && rm -r "$d"'
        ref = subprocess.run(['ssh', '-o', 'BatchMode=yes', a.ref[4:], run], input=packed.getvalue(), capture_output=True)
    else:
        ref = subprocess.run([a.ref, '-lc', 'cd "$0" && bash ref.sh', d], capture_output=True)
    ours = ours.communicate()[0]



def same(script, out):
    """What a script printed, without the differences that are meant to be."""
    status, text = out.split(' ', 1)
    text = base64.b64decode(text).decode(errors='replace')
    text = re.sub(r"(unexpected end of file) \(expected .*\)", r'\1', text)  # qpsh says for what
    text = re.sub(r'(?m)^(\d+: line \d+:) .*(: bad substitution)$', r'\1\2', text)  # the word or all of the text
    text = re.sub(r'(?m)^(.*: bad array subscript\n)\1+', r'\1', text)  # said twice
    text = re.sub(r'(?m)^\d+: line \d+: (.*\\.*: )(No such file or directory|command not found)$', r'\1', text)  # a path in Windows
    text = re.sub(r'(?m)^\d+: line \d+: \[\[: invalid regular.*\n', '', text)  # bash 5.2 says nothing
    if re.search(r'''<<['"]?E|(}|done) <<<''', script):
        text = re.sub(r'(?m)^(\d+): line \d+', r'\1: line', text)  # the document's end or start
    return status + ' ' + base64.b64encode(text.encode()).decode()


table = lambda p: {l.split(' ', 1)[0]: l.split(' ', 1)[1] for l in p.decode().splitlines()}
ref, got = table(ref.stdout), table(ours)
if a.tool == 'shell' and a.show:
    ref, got = ({s: same(calls[s], v) for s, v in t.items()} for t in (ref, got))
# (`*/` and `\\*` find other things where `\\` separates folders.)
windows = lambda v: b'$Recycle.Bin' in base64.b64decode(v.split(' ', 1)[-1] + '==')
bad = [s for s in calls if not (a.tool == 'shell' and a.show and s in got and windows(got[s])) and ( s not in ref or got.get(s) != ref[s])]
if a.show:
    text = lambda v: v and v.split(' ', 1)[0] + ' ' + repr(base64.b64decode(v.split(' ', 1)[1]))
    ref, got = ({s: text(v) for s, v in t.items()} for t in (ref, got))
for s in bad[:a.limit]:
    if a.show and a.tool == 'shell' and s in ref and s in got:
        # The first line that differs.
        both = [t[s].split(' ', 1)[0].encode() + b' ' + eval(t[s].split(' ', 1)[1]) for t in (ref, got)]
        x, y = (b.decode(errors='replace').split('\n') for b in both)
        i = next((i for i, (p, q) in enumerate(zip(x, y)) if p != q), min(len(x), len(y)))
        body = '\n'.join(l for l in calls[s].split('\n')[1:] if not l.startswith(('p() {', 'f() {', 'mkdir w$$', 'echo "end')))
        print(f'seed {s}:\n{body}  status, bash {x[i:i + 2]}\n  status, qpsh {y[i:i + 2]}\n'.replace('status, ', '' if i else 'status '))
        continue
    print(f'seed {s}: {calls[s]}\n  reference {ref.get(s)}\n  qpsh      {got.get(s)}')
print(f'{len(calls)} calls, {len(bad)} different ({sum(not r.startswith("0 ") for r in ref.values())} refused by the reference)')
raise SystemExit(bool(bad))
