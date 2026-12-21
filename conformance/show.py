#!/usr/bin/env python3
"""Show the cases where qpsh differs from bash: show.py FAILS.json FILE [MAX]"""
import json, sys
fails = json.load(open(sys.argv[1], encoding='utf-8', errors='surrogateescape'))
want = sys.argv[2]
mx = int(sys.argv[3]) if len(sys.argv) > 3 else 99
n = 0
for x in fails:
    if x['file'] != want and x['file'] != want + '.test.sh':
        continue
    n += 1
    if n > mx:
        break
    print('=' * 8, '#%d %s (line %d)' % (x['idx'], x['name'], x['line']))
    print(x['code'].rstrip()[:900])
    print('--- bash [%s]: %r' % (x['bash_status'], x['bash_stdout'][:400]))
    print('--- qpsh [%s]: %r' % (x['qpsh_status'], x['qpsh_stdout'][:400]))
    e = x['qpsh_stderr'].strip()
    if e:
        print('--- qpsh stderr: %r' % e[:300])
