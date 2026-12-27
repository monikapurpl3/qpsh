"""Run a command that can't take the PC down with it.

    python -I bench/guard.py [--memory GB] [--processes N] [--minutes N] COMMAND ...

COMMAND and all it starts, however deep, share one Windows job object: together they get at
most that much memory and that many processes at a time, and all of them end when the
command does, when the time is up, or when this script is closed. For test suites of other
projects above all: one that started copies of itself once used up all memory.
"""
import sys

if sys.platform != 'win32':
    sys.exit('guard: this needs Python for Windows, not MSYS2 or Cygwin')

import argparse
import ctypes
import os
import shutil
import subprocess
from ctypes import wintypes

ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
ap.add_argument('--memory', type=float, default=6, help='GB for all of them together (6)')
ap.add_argument('--processes', type=int, default=150, help='processes at a time (150)')
ap.add_argument('--minutes', type=float, default=10, help='then all are ended (10)')
ap.add_argument('command', nargs=argparse.REMAINDER)
a = ap.parse_args()
if not a.command:
    ap.error('no command')
found = shutil.which(a.command[0])
if not found:
    sys.exit(f'guard: {a.command[0]}: not found')
if 'windowsapps' in os.path.abspath(found).lower().split(os.sep):
    # Windows starts these itself, as no child of ours and in no job of ours.
    sys.exit(f'guard: {found} is from the Microsoft Store and would run outside of the limits')

k = ctypes.WinDLL('kernel32', use_last_error=True)
k.CreateJobObjectW.restype = wintypes.HANDLE
k.GetCurrentProcess.restype = wintypes.HANDLE
k.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
k.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
k.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p]
k.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]


class Basic(ctypes.Structure):
    _fields_ = [('process_time', ctypes.c_int64), ('job_time', ctypes.c_int64), ('flags', wintypes.DWORD), ('min_ws', ctypes.c_size_t),
                ('max_ws', ctypes.c_size_t), ('processes', wintypes.DWORD), ('affinity', ctypes.c_size_t), ('priority', wintypes.DWORD),
                ('scheduling', wintypes.DWORD)]


class Extended(ctypes.Structure):
    _fields_ = [('basic', Basic), ('io', ctypes.c_uint64 * 6), ('process_memory', ctypes.c_size_t), ('job_memory', ctypes.c_size_t),
                ('peak_process', ctypes.c_size_t), ('peak_job', ctypes.c_size_t)]


EXTENDED = 9
job = k.CreateJobObjectW(None, None)
limits = Extended()
# KILL_ON_JOB_CLOSE | JOB_MEMORY | ACTIVE_PROCESS | PRIORITY_CLASS
limits.basic.flags = 0x2000 | 0x200 | 0x8 | 0x20
limits.basic.processes = a.processes + 1
limits.basic.priority = 0x4000  # below normal: the desktop stays usable
limits.job_memory = int(a.memory * 2**30)
if not k.SetInformationJobObject(job, EXTENDED, ctypes.byref(limits), ctypes.sizeof(limits)):
    sys.exit(f'guard: no limits: {ctypes.WinError(ctypes.get_last_error())}')
# This script is in the job as well, so nothing starts outside it.
if not k.AssignProcessToJobObject(job, k.GetCurrentProcess()):
    sys.exit(f'guard: no job: {ctypes.WinError(ctypes.get_last_error())}')

try:
    code = subprocess.run([found] + a.command[1:], timeout=a.minutes * 60).returncode
except subprocess.TimeoutExpired:
    print(f'guard: ended after {a.minutes:g} minutes', file=sys.stderr)
    code = 124
except OSError as e:
    print(f'guard: {a.command[0]}: {e}', file=sys.stderr)
    code = 127
k.QueryInformationJobObject(job, EXTENDED, ctypes.byref(limits), ctypes.sizeof(limits), None)
print(f'guard: at most {limits.peak_job / 2**30:.2f} of {a.memory:g} GB', file=sys.stderr)
sys.stdout.flush()
sys.stderr.flush()
k.TerminateJobObject(job, code & 0xFFFFFFFF)
