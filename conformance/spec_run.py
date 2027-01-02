#!/usr/bin/env python3
"""Run the Oils spec tests (spec/*.test.sh) with one shell and record what
it prints, the way Oils' own harness runs them: the case on stdin, a fresh
$TMP directory as the working directory, SH/TMP/REPO_ROOT/LC_ALL set.

  spec_run.py --shell PATH --oils OILS_DIR --tmp TMPBASE --out results.json [FILE...]

With no FILE, every spec file whose compare_shells line names bash.
Also usable as a module: parse() reads a spec file.
"""
import argparse, base64, json, os, re, shutil, subprocess, sys, concurrent.futures

KV = re.compile(r'##\s+(?:(OK(?:-\d)?|BUG(?:-\d)?|N-I)\s+([\w+/]+)\s+)?([\w\-]+):\s*(.*)$')
END = re.compile(r'##\s+END\s*$')


def parse(path):
    """(compare_shells, [case]) where case = {name, code, line, meta, per_shell}."""
    with open(path, 'rb') as f:
        text = f.read().decode('utf-8', 'surrogateescape')
    lines = text.split('\n')
    shells = []
    cases = []
    i = 0
    n = len(lines)
    while i < n and not lines[i].startswith('#### '):
        m = re.match(r'##\s+compare_shells:\s*(.*)$', lines[i])
        if m:
            shells = m.group(1).split()
        i += 1
    while i < n:
        if not lines[i].startswith('#### '):
            i += 1
            continue
        case = {'name': lines[i][5:].strip(), 'line': i + 1, 'meta': {}, 'per_shell': {}}
        i += 1
        code = []
        while i < n and not lines[i].startswith('#### ') and not KV.match(lines[i]):
            code.append(lines[i])
            i += 1
        # Trailing blank lines belong to the separator, not the code.
        while code and code[-1].strip() == '':
            code.pop()
        case['code'] = '\n'.join(code) + '\n'
        while i < n and KV.match(lines[i]):
            qual, sh, key, value = KV.match(lines[i]).groups()
            i += 1
            if key in ('STDOUT', 'STDERR'):
                vals = []
                while i < n and not END.match(lines[i]) and not KV.match(lines[i]) and not lines[i].startswith('#### '):
                    vals.append(lines[i] + '\n')
                    i += 1
                if i < n and END.match(lines[i]):
                    i += 1
                key = key.lower()
                value = ''.join(vals)
            elif key in ('stdout', 'stderr'):
                value = value + '\n'
            elif key.endswith('-json'):
                key = key[:-5]
                value = json.loads(value)
            if qual:
                for s in sh.split('/'):
                    d = case['per_shell'].setdefault(s, {})
                    d['qualifier'] = qual
                    d[key] = value
            else:
                case['meta'][key] = value
            # Skip blank lines between metadata lines.
            while i < n and lines[i].strip() == '' and i + 1 < n and KV.match(lines[i + 1]):
                i += 1
        cases.append(case)
    return shells, cases


def expected(case, shell='bash'):
    """(stdout or None, status, qualifier) the spec expects from a shell."""
    ps = case['per_shell'].get(shell, {})
    out = ps.get('stdout', case['meta'].get('stdout'))
    st = ps.get('status', case['meta'].get('status', 0))
    return out, int(st), ps.get('qualifier')


def run_case(shell, oils, tmpbase, fname, idx, case, timeout, extra_env):
    d = os.path.join(tmpbase, '%s-%03d' % (os.path.basename(fname).replace('.test.sh', ''), idx))
    # (Nothing of an earlier run, maybe of another shell.)
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d, exist_ok=True)
    # $SH is a name, as on Linux: cases ask `case $SH in bash)`. The shell's folder comes
    # behind the two with the tests' own helpers.
    path = os.environ.get('SPEC_PATH', os.environ.get('PATH', '')).split(os.pathsep)
    path[2:2] = [os.path.dirname(os.path.abspath(shutil.which(shell) or shell))]
    env = {
        'PATH': os.pathsep.join(path),
        'TMP': d,
        'LC_ALL': 'C.UTF-8',
        'REPO_ROOT': oils,
        'SH': os.path.splitext(os.path.basename(shell))[0],
        'PYTHON': sys.executable.replace('\\', '/'),  # for shim/python2
    }
    for k in ('SystemRoot', 'SYSTEMROOT', 'windir', 'TEMP', 'USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'ProgramFiles', 'ProgramData', 'COMSPEC'):
        if k in os.environ:
            env[k] = os.environ[k]
    if re.search(r'\$SH\b.* -i\b', case['code']):
        # (Its settings are nobody's: bash finds those of the account otherwise.)
        env['HOME'] = os.path.join(tmpbase, 'home').replace('\\', '/')
        os.makedirs(env['HOME'], exist_ok=True)
    env.update(extra_env)
    try:
        p = subprocess.run([shell], input=case['code'].encode('utf-8', 'surrogateescape'), cwd=d, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
        out, err, st = p.stdout, p.stderr, p.returncode
    except subprocess.TimeoutExpired as e:
        out, err, st = e.stdout or b'', e.stderr or b'', 'timeout'
    return {
        'file': os.path.basename(fname), 'idx': idx, 'name': case['name'], 'line': case['line'],
        'stdout': out.decode('utf-8', 'surrogateescape'),
        'stderr': err.decode('utf-8', 'surrogateescape')[-2000:],
        'status': st,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--shell', required=True)
    ap.add_argument('--oils', required=True)
    ap.add_argument('--tmp', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--jobs', type=int, default=8)
    ap.add_argument('--timeout', type=float, default=10)
    ap.add_argument('--env', action='append', default=[])
    ap.add_argument('files', nargs='*')
    a = ap.parse_args()
    extra = dict(e.split('=', 1) for e in a.env)
    files = a.files
    if not files:
        sd = os.path.join(a.oils, 'spec')
        files = []
        for f in sorted(os.listdir(sd)):
            if f.endswith('.test.sh'):
                shells, _ = parse(os.path.join(sd, f))
                if 'bash' in shells:
                    files.append(os.path.join(sd, f))
    jobs = []
    for f in files:
        _, cases = parse(f)
        for i, c in enumerate(cases):
            jobs.append((f, i, c))
    results = []
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        futs = [ex.submit(run_case, a.shell, a.oils, a.tmp, f, i, c, a.timeout, extra) for f, i, c in jobs]
        for k, fu in enumerate(futs):
            results.append(fu.result())
            if k % 500 == 0:
                print('%d/%d' % (k, len(futs)), file=sys.stderr, flush=True)
    with open(a.out, 'w', encoding='utf-8', errors='surrogateescape') as f:
        json.dump(results, f)
    print('%d cases from %d files' % (len(results), len(files)), file=sys.stderr)


if __name__ == '__main__':
    main()
