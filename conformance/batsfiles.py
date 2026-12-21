"""Run bats-core's own test files one by one with a time limit and sum up.

  python -I batsfiles.py --shell C:/path/qpsh.exe --bats bats-core-1.14.0 --bin DIR --out OUTDIR

--bin is the directory with qpsh's installed tools (put first on PATH).
Each file's TAP output goes to OUTDIR/NAME.tap.
"""
import argparse, concurrent.futures, os, subprocess


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--shell', required=True)
    ap.add_argument('--bats', required=True, help='the extracted bats-core source tree')
    ap.add_argument('--bin', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--timeout', type=float, default=180)
    ap.add_argument('--jobs', type=int, default=4)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    env = dict(os.environ)
    sysdir = os.path.join(os.environ.get('SystemRoot', r'C:\Windows'), 'System32')
    env['PATH'] = os.pathsep.join([a.bin, sysdir, os.path.dirname(sysdir)])
    files = sorted(f for f in os.listdir(os.path.join(a.bats, 'test')) if f.endswith('.bats'))

    def run(f):
        try:
            p = subprocess.run([a.shell, 'bin/bats', '--tap', 'test/' + f], cwd=a.bats, env=env,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               timeout=a.timeout)
            out = p.stdout.decode('utf-8', 'replace')
        except subprocess.TimeoutExpired as e:
            out = (e.stdout or b'').decode('utf-8', 'replace') + '\n[timeout]'
        with open(os.path.join(a.out, f + '.tap'), 'w', encoding='utf-8') as fh:
            fh.write(out)
        lines = out.splitlines()
        plan = next((l for l in lines if l.startswith('1..')), '1..?')
        ok = sum(l.startswith('ok') for l in lines)
        nok = sum(l.startswith('not ok') for l in lines)
        return f, plan, ok, nok, '[timeout]' in out

    tot = [0, 0]
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        for f, plan, ok, nok, to in ex.map(run, files):
            tot[0] += ok
            tot[1] += nok
            print('%-32s %-7s ok %3d  not ok %3d %s' % (f, plan, ok, nok, 'TIMEOUT' if to else ''))
    print('total ok', tot[0], 'not ok', tot[1])


if __name__ == '__main__':
    main()
