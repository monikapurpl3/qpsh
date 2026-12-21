import re, sys, collections
res = collections.defaultdict(lambda: collections.defaultdict(list))
cur = None
for l in open(sys.argv[1], encoding='utf-8', errors='replace'):
    m = re.match(r'== (\w+) run', l)
    if m: cur = m.group(1); continue
    m = re.match(r'(\S+)\s+(\d+) ms', l)
    if m and cur: res[m.group(1)][cur].append(int(m.group(2)))
names = sys.argv[2:] or ['base', 'main']
print('%-12s' % 'segment' + ''.join('%10s' % n for n in names) + '   change')
tot = collections.Counter()
for seg, d in res.items():
    v = [min(d[n]) if d[n] else 0 for n in names]
    for n, x in zip(names, v): tot[n] += x
    print('%-12s' % seg + ''.join('%7d ms' % x for x in v) + '  %+6.1f%%' % (100 * (v[-1] - v[0]) / max(v[0], 1)))
v = [tot[n] for n in names]
print('%-12s' % 'TOTAL' + ''.join('%7d ms' % x for x in v) + '  %+6.1f%%' % (100 * (v[-1] - v[0]) / max(v[0], 1)))
