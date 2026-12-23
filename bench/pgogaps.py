"""What is hot in real use but hardly run by the training, bench/train.sh.

  python -I bench/pgogaps.py target/pgo/qpsh.profdata HOTSPOTS.TSV... [--top 60]

qpsh.profdata is what bench/pgo.sh counted. HOTSPOTS.TSV comes from Intel
VTune, on a qpsh with full symbols doing some real work (a configure
script, a large make, bench/commands.py's workloads...):

  cargo build --profile profiling -p qpsh
  vtune -collect hotspots -no-follow-child -r DIR -- qpsh.exe SCRIPT
  vtune -report hotspots -r DIR -group-by function -format csv -csv-delimiter tab -report-output HOTSPOTS.TSV

(-no-follow-child: following every compiler that configure starts takes
VTune many minutes, and qpsh's own tools run inside its process.)

"low" marks what the training runs less than 1,000 times: add something
like that work to bench/train.sh, as PGO makes code that never ran slower.
Functions without a count were part of their caller when the counters were
put in, and are counted there. Needs llvm-cxxfilt, from an LLVM on PATH or
in Program Files.
"""
import argparse
import collections
import csv
import re
import shutil
import subprocess


def lines(argv, text=None):
    return subprocess.run(argv, input=text, capture_output=True, text=True, check=True).stdout.splitlines()


def closing(s):
    """Where the `<` that s starts with ends."""
    depth = 0
    for i, c in enumerate(s):
        depth += (c == '<') - (c == '>')
        if depth == 0:
            return i
    return len(s) - 1


def plain(name):
    """crate::module::Type::function, without hashes and generics."""
    name = re.sub(r'\[[0-9a-f]{8,}\]', '', name).replace('->', '  ')
    # `<Type>::method` and `<Type as Trait>::method` are Type::method.
    while name.startswith('<'):
        end = closing(name)
        inner, depth = name[1:end], 0
        for i, c in enumerate(inner):
            depth += (c == '<') - (c == '>')
            if depth == 0 and inner.startswith(' as ', i):
                inner = inner[:i]
                break
        name = inner + name[end + 1:]
    out, depth = '', 0
    for c in name:
        depth += c == '<'
        if depth == 0:
            out += c
        depth -= c == '>'
    out = re.sub(r'::\$?(\{?closure[^:]*\}?|env)\$?\d*', '::{closure}', out)
    return re.sub(r'(::)+', '::', out).strip(': ')


def short(name):
    return '::'.join(plain(name).split('::')[-2:])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('profdata')
    ap.add_argument('hotspots', nargs='+')
    ap.add_argument('--top', type=int, default=60)
    a = ap.parse_args()
    filt = shutil.which('llvm-cxxfilt') or r'C:\Program Files\LLVM\bin\llvm-cxxfilt.exe'
    profdata = lines(['rustc', '--print', 'sysroot'])[0] + r'\lib\rustlib\x86_64-pc-windows-msvc\bin\llvm-profdata.exe'

    counted, name = [], None
    for l in lines([profdata, 'show', '--all-functions', '--counts', a.profdata]):
        if m := re.match(r'^  (\S.*):$', l):
            name = m[1].split(';')[-1]
        elif name and 'Block counts:' in l:
            counted.append((name, max(map(int, re.findall(r'\d+', l.split(':', 1)[1])), default=0)))
    counts = {}
    for name, (_, c) in zip(lines([filt], '\n'.join(n for n, _ in counted)), counted):
        counts[short(name)] = max(counts.get(short(name), 0), c)

    hot, total = collections.Counter(), 0.0
    for f in a.hotspots:
        with open(f, encoding='utf-8', errors='replace', newline='') as fh:
            for row in csv.DictReader(fh, delimiter='\t'):
                time = float(next((v for k, v in row.items() if k and k.startswith('CPU Time')), 0) or 0)
                total += time
                # The standard library comes compiled: no counters there.
                if 'qpsh' in (row.get('Module') or '') and not re.match(r'(std|core|alloc|hashbrown)::|mem(cmp|cpy|set|move)|func@', plain(row['Function'])):
                    hot[row['Function']] += time
    print(f'{len(counted)} functions counted; VTune: {total:.2f} s of CPU, {sum(hot.values()):.2f} s of it in qpsh\'s own functions')
    print(f'{"CPU s":>8} {"most runs":>12}  function')
    for name, time in hot.most_common(a.top):
        c = counts.get(short(name))
        print(f'{time:8.3f} {"-" if c is None else c:>12}  {plain(name)[:90]}{"  low" if c is not None and c < 1000 else ""}')


if __name__ == '__main__':
    main()
