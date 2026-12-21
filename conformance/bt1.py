#!/usr/bin/env python3
"""Run single bash tests (run-NAME) with a shell, full diff output to OUTDIR/NAME.txt.

  bt1.py --shell PATH --tests DIR --tmp TMPDIR --outdir DIR NAME...
"""
import argparse, os, subprocess, concurrent.futures


def run(a, name):
    tmp = os.path.join(a.tmp, name)
    os.makedirs(tmp, exist_ok=True)
    env = dict(os.environ)
    env['THIS_SH'] = a.shell
    env['TMPDIR'] = tmp
    env['BASH_TSTOUT'] = os.path.join(tmp, 'bashtst-' + name)
    env['PATH'] = a.tests + os.pathsep + env.get('PATH', '')
    env.pop('BASH_ENV', None)
    env.pop('SHELLOPTS', None)
    env['LC_ALL'] = 'C'
    try:
        p = subprocess.run([a.shell, './run-' + name], cwd=a.tests, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, timeout=a.timeout)
        out = p.stdout.decode('utf-8', 'replace')
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b'').decode('utf-8', 'replace') + '\n[timeout]'
    open(os.path.join(a.outdir, name + '.txt'), 'w', encoding='utf-8').write(out)
    lost = sum(1 for l in out.splitlines() if l.startswith('> ') or l == '>')
    return name, lost


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--shell', required=True)
    ap.add_argument('--tests', required=True)
    ap.add_argument('--tmp', required=True)
    ap.add_argument('--outdir', required=True)
    ap.add_argument('--timeout', type=int, default=30)
    ap.add_argument('names', nargs='+')
    a = ap.parse_args()
    os.makedirs(a.outdir, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(8) as ex:
        for name, lost in ex.map(lambda n: run(a, n), a.names):
            print('%-14s %d lines lost' % (name, lost))


if __name__ == '__main__':
    main()
