#!/usr/bin/env python3
"""Time `./configure` of release tarballs under two qpsh builds, alternating,
each run in a fresh extraction; also `qpsh -n configure` (parse only).

  bench_cfg.py --dl DIR --work DIR --mingw DIR --reps N --shell NAME=EXE --shell NAME=EXE TARBALL...
"""
import argparse, os, shutil, subprocess, tarfile, time, statistics


def extract(tb, dest):
    if os.path.exists(dest):
        shutil.rmtree(dest)
    os.makedirs(dest)
    with tarfile.open(tb) as t:
        top = t.getnames()[0].split('/')[0]
        t.extractall(dest, filter='data')
    return os.path.join(dest, top)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dl', required=True)
    ap.add_argument('--work', required=True)
    ap.add_argument('--mingw', required=True)
    ap.add_argument('--reps', type=int, default=2)
    ap.add_argument('--shell', action='append', required=True, help='NAME=EXE')
    ap.add_argument('tarballs', nargs='+')
    a = ap.parse_args()
    shells = [s.split('=', 1) for s in a.shell]
    tbs = a.tarballs
    res = {}
    for tb in tbs:
        name = tb.split('.tar')[0]
        for rep in range(a.reps):
            for sname, exe in shells:
                src = extract(os.path.join(a.dl, tb), os.path.join(a.work, sname))
                env = dict(os.environ)
                env['PATH'] = os.pathsep.join([a.mingw, os.path.dirname(exe), r'C:\Windows\System32', r'C:\Windows'])
                t0 = time.perf_counter()
                subprocess.run([exe, '-n', 'configure'], cwd=src, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                tp = time.perf_counter() - t0
                t0 = time.perf_counter()
                p = subprocess.run([exe, '-c', 'CC=gcc ./configure --disable-nls >cfg.out 2>&1'], cwd=src, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                tc = time.perf_counter() - t0
                res.setdefault((name, sname), []).append((tc, tp, p.returncode))
    print('%-14s' % 'project' + ''.join('%22s' % s for s, _ in shells))
    for tb in tbs:
        name = tb.split('.tar')[0]
        cells = []
        for sname, _ in shells:
            r = res[(name, sname)]
            cells.append('%7.1fs parse %5.0fms st%d' % (min(x[0] for x in r), 1000 * min(x[1] for x in r), r[-1][2]))
        print('%-14s' % name + '  '.join(cells))


if __name__ == '__main__':
    main()
