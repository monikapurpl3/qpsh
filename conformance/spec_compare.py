#!/usr/bin/env python3
"""Compare spec_run.py results: qpsh against bash's actual output, and
both against the Oils spec's expectations for bash.

  spec_compare.py OILS_DIR bash.json qpsh.json [--fails FILE] [--file NAME]
"""
import json, os, sys, collections
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import spec_run


def norm_status(s):
    return s if isinstance(s, str) else (s & 0xFF if s >= 0 else (-s + 128))


def main():
    oils, bjson, qjson = sys.argv[1:4]
    fails_out = None
    only = None
    args = sys.argv[4:]
    while args:
        a = args.pop(0)
        if a == '--fails':
            fails_out = args.pop(0)
        elif a == '--file':
            only = args.pop(0)
    bash = {(r['file'], r['idx']): r for r in json.load(open(bjson, encoding='utf-8', errors='surrogateescape'))}
    qpsh = {(r['file'], r['idx']): r for r in json.load(open(qjson, encoding='utf-8', errors='surrogateescape'))}
    cases = {}
    for f in sorted({k[0] for k in bash}):
        _, cs = spec_run.parse(os.path.join(oils, 'spec', f))
        for i, c in enumerate(cs):
            cases[(f, i)] = c
    per_file = collections.defaultdict(lambda: [0, 0, 0, 0])  # total, qpsh==bash, bash==spec, qpsh==spec
    fails = []
    for k, c in sorted(cases.items()):
        if only and k[0] != only:
            continue
        b, q = bash.get(k), qpsh.get(k)
        if not b or not q:
            continue
        exp_out, exp_st, _ = spec_run.expected(c, 'bash')
        bs, qs = norm_status(b['status']), norm_status(q['status'])
        same = b['stdout'] == q['stdout'] and bs == qs
        b_spec = (exp_out is None or b['stdout'] == exp_out) and bs == exp_st
        q_spec = (exp_out is None or q['stdout'] == exp_out) and qs == exp_st
        t = per_file[k[0]]
        t[0] += 1
        t[1] += same
        t[2] += b_spec
        t[3] += q_spec
        if not same:
            fails.append({'file': k[0], 'idx': k[1], 'name': c['name'], 'line': c['line'], 'code': c['code'],
                          'bash_stdout': b['stdout'], 'bash_status': bs, 'qpsh_stdout': q['stdout'], 'qpsh_status': qs,
                          'qpsh_stderr': q['stderr'], 'bash_matches_spec': b_spec, 'qpsh_matches_spec': q_spec})
    tot = [sum(v[i] for v in per_file.values()) for i in range(4)]
    width = max((len(f) for f in per_file), default=10)
    for f, t in sorted(per_file.items(), key=lambda kv: kv[1][1] / kv[1][0]):
        print('%-*s %4d cases  qpsh=bash %5.1f%%  (bash=spec %5.1f%%, qpsh=spec %5.1f%%)' % (width, f, t[0], 100 * t[1] / t[0], 100 * t[2] / t[0], 100 * t[3] / t[0]))
    print('%-*s %4d cases  qpsh=bash %5.1f%%  (bash=spec %5.1f%%, qpsh=spec %5.1f%%)' % (width, 'TOTAL', tot[0], 100 * tot[1] / tot[0], 100 * tot[2] / tot[0], 100 * tot[3] / tot[0]))
    if fails_out:
        with open(fails_out, 'w', encoding='utf-8', errors='surrogateescape') as f:
            json.dump(fails, f, indent=1)


if __name__ == '__main__':
    main()
