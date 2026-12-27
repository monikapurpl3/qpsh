#!/usr/bin/env python3
"""bash's own test scripts one by one, each compared with what real bash prints.

bashtests.py runs them as bash does, with one result for a whole group. Here every
*.tests and *.sub runs on its own, so that a difference is next to the lines that make it.

  scripts.py record SHELL TESTS OUT [NAME...]     run them; OUT/NAME.out is what each prints
  scripts.py compare REF OUT [-v] [NAME...]       REF: `record` with bash on Linux; -v shows the lines

SHELL and TESTS (the folder tests of bash's source, with recho, zecho and printenv built) are
absolute paths. Record qpsh as a copy named bash.exe. Each script gets a small environment, an
empty HOME and 20 seconds.
"""
import concurrent.futures
import difflib
import os
import subprocess
import sys


def record(shell, tests, out, names):
    names = names or sorted(f for f in os.listdir(tests) if f.endswith(('.sub', '.tests')))
    out = os.path.abspath(out)
    os.makedirs(out, exist_ok=True)

    def run(n):
        tmp = os.path.join(out, 'tmp-' + n)
        os.makedirs(tmp, exist_ok=True)
        system = r'C:\Windows\System32;C:\Windows' if os.name == 'nt' else '/usr/bin:/bin'
        env = {'PATH': tests + os.pathsep + system, 'HOME': tmp, 'TMPDIR': tmp.replace('\\', '/'), 'THIS_SH': shell,
               'LC_ALL': 'C', 'BASH_TSTOUT': tmp + '/tst'}
        if os.name == 'nt':
            env |= {'SYSTEMROOT': r'C:\WINDOWS', 'SYSTEMDRIVE': 'C:', 'USERPROFILE': tmp, 'LOCALAPPDATA': tmp,
                    'TEMP': tmp, 'TMP': tmp, 'ORGANIC_AUTO': '0'}
        try:
            p = subprocess.run([shell, './' + n], cwd=tests, env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=20)
            o = p.stdout + b'[status %d]\n' % p.returncode
        except subprocess.TimeoutExpired as e:
            o = (e.stdout or b'') + b'\n[timeout]\n'
        for a, b in ((tests, b'TESTS'), (shell, b'SHELL'), (tmp.replace('\\', '/'), b'TMPDIR')):
            o = o.replace(a.encode(), b)
        with open(os.path.join(out, n + '.out'), 'wb') as f:
            f.write(o)

    with concurrent.futures.ThreadPoolExecutor(8) as ex:
        list(ex.map(run, names))


def compare(ref, out, args):
    verbose = '-v' in args
    names = [a if '.' in a else a + '.sub' for a in args if a != '-v']
    files = sorted(f for f in os.listdir(ref) if f.endswith('.out') and (not names or f[:-4] in names))

    def lines(d, f):
        try:
            with open(os.path.join(d, f), 'rb') as h:
                return h.read().decode('utf-8', 'backslashreplace').replace('\r\n', '\n').splitlines()
        except FileNotFoundError:
            return ['[not run]']

    ranked, total, lost = [], 0, 0
    for f in files:
        want = lines(ref, f)
        diff = list(difflib.unified_diff(want, lines(out, f), lineterm='', n=0))[2:]
        total += len(want)
        lost += sum(x.startswith('-') for x in diff)
        if diff:
            ranked.append((sum(x[0] in '+-' for x in diff), f[:-4]))
            if verbose:
                print('########', f[:-4], *(x[:170] for x in diff), sep='\n')
    if not verbose:
        print(*(f'{n}:{c}' for c, n in sorted(ranked, reverse=True)))
    print(f'{len(files) - len(ranked)} of {len(files)} scripts the same, {100 * (total - lost) / max(total, 1):.1f}% of {total} lines')


if __name__ == '__main__':
    match sys.argv[1:]:
        case ['record', shell, tests, out, *names]:
            record(shell, tests, out, names)
        case ['compare', ref, out, *args]:
            compare(ref, out, args)
        case _:
            sys.exit(__doc__)
