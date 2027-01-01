#!/usr/bin/env python3
"""Run bash's own test suite (tests/run-*) with a shell and record, per
test, how many diff lines it printed against the .right file.

  bashtests.py --shell PATH --tests DIR --tmp TMPDIR --out results.json [NAME...]
"""
import argparse, json, os, subprocess, concurrent.futures, sys


def run(shell, tests, tmp, name, timeout):
    env = dict(os.environ)
    env['THIS_SH'] = shell
    env['TMPDIR'] = tmp
    env['BASH_TSTOUT'] = os.path.join(tmp, 'bashtst-' + name)
    # (BT_PATH: for a harness started from an MSYS2 shell, which changes PATH.)
    env['PATH'] = tests + os.pathsep + env.get('BT_PATH', env.get('PATH', ''))
    env.pop('BASH_ENV', None)
    env.pop('SHELLOPTS', None)
    env['LC_ALL'] = 'C'
    try:
        p = subprocess.run([shell, './run-' + name], cwd=tests, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, timeout=timeout)
        out = p.stdout.decode('utf-8', 'replace')
        st = p.returncode
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b'').decode('utf-8', 'replace') + '\n[timeout]'
        st = 'timeout'
    diff = [l for l in out.splitlines() if l.startswith('< ') or l.startswith('> ') or l in ('<', '>')]
    # Expected lines missing from the output ("> " in the diff), counted on
    # all of it; only the stored copy is shortened.
    lost = sum(1 for l in out.splitlines() if l.startswith('> ') or l == '>')
    # Without a comparison there is nothing to count: that isn't a perfect score.
    if 'diff: command not found' in out or 'diff: not found' in out or st not in (0, 1, 'timeout'):
        st, lost = 'no diff', 1 << 30
    return {'name': name, 'status': st, 'diff_lines': len(diff), 'lost': lost, 'timeout': st in ('timeout', 'no diff'), 'output': out[-6000:]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--shell', required=True)
    ap.add_argument('--tests', required=True)
    ap.add_argument('--tmp', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--jobs', type=int, default=1)
    ap.add_argument('--timeout', type=float, default=120)
    ap.add_argument('names', nargs='*')
    a = ap.parse_args()
    names = a.names or sorted(f[4:] for f in os.listdir(a.tests) if f.startswith('run-') and f not in ('run-all', 'run-minimal', 'run-gprof'))
    os.makedirs(a.tmp, exist_ok=True)
    res = []
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        for r in ex.map(lambda n: run(a.shell, a.tests, a.tmp, n, a.timeout), names):
            res.append(r)
            print('%-22s %s' % (r['name'], 'ok' if r['diff_lines'] == 0 and not r['timeout'] else ('timeout' if r['timeout'] else '%d diff lines' % r['diff_lines'])), file=sys.stderr, flush=True)
    json.dump(res, open(a.out, 'w'), indent=1)


if __name__ == '__main__':
    main()
