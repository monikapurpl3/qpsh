"""Where the time goes below qpsh: in Windows' kernel and in Microsoft Defender.

    python -I bench/kernel.py [--qpsh EXE] [--msys C:/msys64] [--keep FOLDER] [WORK...]

VTune shows qpsh's own code (bench/profile.py). This records the whole PC with Windows
Performance Recorder (wpr, part of the Windows Performance Toolkit) while qpsh does something,
and then MSYS2's bash the same, and shows for each:

  time       from start to end, per file or program
  own        CPU time in the programs' own code and DLLs
  kernel     CPU time of the same programs in the kernel and its drivers
  Defender   CPU time of Defender's process meanwhile
  filters    how long Defender's file filter (WdFilter) and others held up file operations;
             this is part of `time`, and of what other tools call the kernel

It needs an elevated terminal, and nothing else running: wpr records everything.
"""
import argparse
import collections
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

KIT = os.path.expandvars(r'%ProgramFiles(x86)%\Windows Kits\10\Windows Performance Toolkit')
PROFILE = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'kernel.wprp') + '!Qpsh'
FILES = 1500

ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
ap.add_argument('--qpsh', default=os.path.expandvars(r'%USERPROFILE%\.qpsh\bin\qpsh.exe'))
ap.add_argument('--msys', default='C:/msys64')
ap.add_argument('--keep', help='keep the traces (.etl) in this folder, for Windows Performance Analyzer')
ap.add_argument('work', nargs='*', help='some of: start programs pipes write read make')
a = ap.parse_args()

# What is done: a script, how many times the shell is started for it, how many units it is.
WORK = {
    'start': ('start a shell', ':', 100, 100),
    'programs': ('start a program from a script', 'i=0; while [ $i -lt 150 ]; do /c/Windows/System32/hostname.exe >/dev/null; i=$((i+1)); done', 1, 150),
    'pipes': ('$(...) with a pipe', 'i=0; while [ $i -lt 150 ]; do x=$(echo a | sed s/a/b/); i=$((i+1)); done', 1, 150),
    'write': ('unpack small files (tar)', 'tar -xf files.tar -C out', 1, FILES),
    'read': ('search small files (grep -r)', 'grep -rc nothing files >/dev/null', 1, FILES),
    'make': ('make -j8, a recipe that starts a program', 'make -s -j8 >/dev/null', 1, 150),
}


def tool(name):
    path = shutil.which(name) or os.path.join(KIT, name + '.exe')
    if not os.path.exists(path):
        sys.exit(f'kernel.py: {name} is missing: it is part of the Windows Performance Toolkit')
    return path


wpr, xperf = tool('wpr'), tool('xperf')
if 'not recording' not in subprocess.run([wpr, '-status'], capture_output=True, text=True).stdout:
    sys.exit('kernel.py: wpr is recording already (`wpr -cancel` ends that)')


def prepare(d):
    os.makedirs(os.path.join(d, 'files'))
    for i in range(FILES):
        with open(os.path.join(d, 'files', f'f{i}.txt'), 'w', newline='\n') as f:
            f.write(f'file {i}\n' * 40)
    subprocess.run([a.qpsh, '-c', 'tar -cf files.tar files'], cwd=d, check=True)
    with open(os.path.join(d, 'Makefile'), 'w', newline='\n') as f:
        f.write('all: ' + ' '.join(f't{i}' for i in range(150)) + '\n%: ; /c/Windows/System32/hostname.exe\n.PHONY: all\n')


def measure(shell, path, script, times, d, etl):
    """Seconds, and what xperf says about the trace."""
    shutil.rmtree(os.path.join(d, 'out'), ignore_errors=True)
    os.mkdir(os.path.join(d, 'out'))
    env = {k: v for k, v in os.environ.items() if k.upper() in ('SYSTEMROOT', 'TEMP', 'TMP', 'USERPROFILE', 'LOCALAPPDATA')}
    env['PATH'] = path
    run = lambda: subprocess.run([shell, '-c', script], cwd=d, env=env, stdin=subprocess.DEVNULL)
    run()  # (everything is in the cache then)
    shutil.rmtree(os.path.join(d, 'out'))
    os.mkdir(os.path.join(d, 'out'))
    time.sleep(1)
    subprocess.run([wpr, '-start', PROFILE, '-filemode'], check=True, stdout=subprocess.DEVNULL)
    try:
        t = time.perf_counter()
        for _ in range(times):
            run()
        t = time.perf_counter() - t
    finally:
        subprocess.run([wpr, '-stop', etl, '-skipPdbGen'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    cpu, filters = etl + '.cpu', etl + '.filters'
    subprocess.run([xperf, '-quiet', '-tle', '-tti', '-i', etl, '-a', 'profile', '-detail', '-ao', cpu, '-a', 'minifilterdelay', '-apfp', '-ao', filters],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return t, open(cpu, encoding='utf-8', errors='replace').read(), open(filters, encoding='utf-8', errors='replace').read()


def split(cpu, filters):
    """Seconds by kind, of the programs that are measured and of Defender."""
    ours = re.compile(r'(?i)(qpsh|bash|sh|make|hostname|tar|grep|sed)(\.exe)?$')
    r = collections.Counter()
    for line in cpu.splitlines()[1:]:
        m = re.match(r'\s*(.+?) \(\s*\d+\),\s*(\d+),\s*[\d.]+,\s*(.+?)\s*$', line)
        if not m:
            continue
        name, us, module = m[1].lower(), int(m[2]) / 1e6, m[3].lower()
        if name.startswith('msmpeng'):
            r['Defender'] += us
        elif ours.match(name):
            r['kernel' if module.endswith('.sys') or module.startswith('ntoskrnl') else 'own'] += us
    for line in filters.splitlines()[1:]:
        p = [x.strip() for x in line.split(',')]
        if len(p) == 3 and p[2].isdigit() and ours.match(p[0]):
            r['WdFilter' if p[1].lower() == 'wdfilter.sys' else 'other filters'] += int(p[2]) / 1e6
    return r


with tempfile.TemporaryDirectory(prefix='qpsh-kernel-', dir=a.keep and os.path.dirname(os.path.abspath(a.keep))) as d:
    prepare(d)
    if a.keep:
        os.makedirs(a.keep, exist_ok=True)
    msys = os.path.normpath(a.msys)
    win = os.path.expandvars(r'%SystemRoot%\System32')
    shells = {'qpsh': (a.qpsh, win), 'MSYS2': (os.path.join(msys, 'usr', 'bin', 'bash.exe'), os.path.join(msys, 'usr', 'bin') + ';' + win)}
    print(f'{"µs for each":42} {"time":>7} {"own":>7} {"kernel":>7} {"Defender":>9} {"WdFilter":>9} {"others":>7}')
    for key in a.work or WORK:
        what, script, times, units = WORK[key]
        for who, (exe, path) in shells.items():
            etl = os.path.join(a.keep or d, f'{key}-{who}.etl')
            t, cpu, filters = measure(exe, path, script, times, d, etl)
            r = split(cpu, filters)
            cells = [t, r['own'], r['kernel'], r['Defender'], r['WdFilter'], r['other filters']]
            print(f'{what if who == "qpsh" else "":34} {who:7}', *(f'{c / units * 1e6:{w}.0f}' for c, w in zip(cells, (7, 7, 7, 9, 9, 7))), flush=True)
