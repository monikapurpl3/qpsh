import json, os, sys
tests = sys.argv[1]
def score(path):
    res = json.load(open(path, encoding='utf-8'))
    tot_exp = tot_ok = passed = 0
    for r in res:
        right = os.path.join(tests, r['name'] + '.right')
        if not os.path.exists(right):
            continue
        exp = len(open(right, 'rb').read().splitlines())
        gt = r['lost'] if 'lost' in r else sum(1 for l in r['output'].splitlines() if l.startswith('> ') or l == '>')
        if r['timeout']:
            gt = exp
        tot_exp += exp; tot_ok += max(exp - gt, 0); passed += r['diff_lines'] == 0 and not r['timeout']
    return passed, len(res), tot_ok, tot_exp
for label, f in zip(sys.argv[2::2], sys.argv[3::2]):
    p, n, ok, exp = score(f)
    print('%-12s %d/%d scripts pass; %d/%d expected lines (%.1f%%)' % (label, p, n, ok, exp, 100 * ok / exp))
