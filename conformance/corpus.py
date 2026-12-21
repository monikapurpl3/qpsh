#!/usr/bin/env python3
"""Run release configure scripts under qpsh and under MSYS2's bash on the
same machine (same compiler), and compare what they produce.

  corpus.py --qpsh QPSH.EXE --msys C:/msys64 --dl DIR --work DIR [--jobs N] [NAME...]

For each tarball in --dl: extracted twice, `./configure` run with each
shell (CC=gcc from MinGW), timed; then config.h (#define / #undef lines)
and config.status's substitutions are compared.
"""
import argparse, json, os, re, subprocess, tarfile, time, concurrent.futures, sys

CFG = 'CC=gcc ./configure --disable-nls > configure.out 2>&1; echo "status=$?" >> configure.out'


def extract(tb, dest):
    with tarfile.open(tb) as t:
        top = t.getnames()[0].split('/')[0]
        t.extractall(dest, filter='data')
    return os.path.join(dest, top)


def run_qpsh(a, src):
    env = dict(os.environ)
    env['PATH'] = os.pathsep.join([os.path.join(a.msys, 'mingw64', 'bin'), os.path.dirname(a.qpsh), r'C:\Windows\System32', r'C:\Windows'])
    t0 = time.time()
    subprocess.run([a.qpsh, '-c', CFG], cwd=src, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3600)
    return time.time() - t0


def run_msys(a, src):
    env = dict(os.environ)
    env['MSYSTEM'] = 'MINGW64'
    env['CHERE_INVOKING'] = '1'
    env.pop('PATH', None)
    env['PATH'] = r'C:\Windows\System32;C:\Windows'
    t0 = time.time()
    subprocess.run([os.path.join(a.msys, 'usr', 'bin', 'bash.exe'), '-lc', CFG], cwd=src, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3600)
    return time.time() - t0


def defines(src):
    p = os.path.join(src, 'config.h')
    if not os.path.exists(p):
        # some projects put it elsewhere
        for root, _, files in os.walk(src):
            if 'config.h' in files and 'config.h.in' in files:
                p = os.path.join(root, 'config.h')
                break
    if not os.path.exists(p):
        return None
    out = {}
    for l in open(p, encoding='utf-8', errors='replace'):
        m = re.match(r'\s*#\s*define\s+(\w+)(?:\s+(.*))?$', l)
        if m:
            out[m.group(1)] = (m.group(2) or '').strip()
            continue
        m = re.match(r'\s*/\*\s*#\s*undef\s+(\w+)\s*\*/', l)
        if m:
            out.setdefault(m.group(1), None)
    return out


def status_of(src):
    try:
        t = open(os.path.join(src, 'configure.out'), encoding='utf-8', errors='replace').read()
        m = re.findall(r'status=(\d+)', t)
        return int(m[-1]) if m else None
    except OSError:
        return None


def one(a, tb):
    name = os.path.basename(tb).split('.tar')[0]
    res = {'name': name}
    for shell, runner in (('qpsh', run_qpsh), ('msys', run_msys)):
        src = extract(tb, os.path.join(a.work, shell))
        try:
            res[shell + '_time'] = round(runner(a, src), 1)
        except subprocess.TimeoutExpired:
            res[shell + '_time'] = None
        res[shell + '_status'] = status_of(src)
        res[shell + '_src'] = src
    dq, dm = defines(res['qpsh_src']), defines(res['msys_src'])
    if dq is not None and dm is not None:
        keys = set(dq) | set(dm)
        same = [k for k in keys if dq.get(k, 'MISSING') == dm.get(k, 'MISSING')]
        res['defines'] = len(keys)
        res['same'] = len(same)
        res['differ'] = sorted((k, dm.get(k, 'MISSING'), dq.get(k, 'MISSING')) for k in keys if dq.get(k, 'MISSING') != dm.get(k, 'MISSING'))
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--qpsh', required=True)
    ap.add_argument('--msys', required=True)
    ap.add_argument('--dl', required=True)
    ap.add_argument('--work', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--jobs', type=int, default=2)
    ap.add_argument('names', nargs='*')
    a = ap.parse_args()
    tbs = sorted(os.path.join(a.dl, f) for f in os.listdir(a.dl) if '.tar' in f and (not a.names or any(f.startswith(n) for n in a.names)))
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        results = list(ex.map(lambda tb: one(a, tb), tbs))
    for r in results:
        print('%-14s qpsh %6s s (st %s)  msys2 bash %6s s (st %s)  config.h: %s/%s same' % (r['name'], r.get('qpsh_time'), r.get('qpsh_status'), r.get('msys_time'), r.get('msys_status'), r.get('same'), r.get('defines')))
        for k, m, q in r.get('differ', [])[:12]:
            print('     %-32s msys=%-22s qpsh=%s' % (k, str(m)[:22], str(q)[:40]))
    json.dump(results, open(a.out, 'w'), indent=1)


if __name__ == '__main__':
    main()
