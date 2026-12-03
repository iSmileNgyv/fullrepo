#!/usr/bin/env python3
"""Usage: ts_oracle.py PROJECT DUMP_JSON. Simplified TS module oracle (no node_modules needed): relative specs from the importing file, bare specs from baseUrl (project root);
probes TS/JS extensions and index files. Bare specs that match no file are packages."""
import json, os, sys
from collections import Counter
root, dump = sys.argv[1], json.load(open(sys.argv[2]))
taken = set(dump['files'])
EXT = ['.ts', '.tsx', '.d.ts', '.js', '.jsx', '.mjs', '.cjs', '.css']
def probe(base):
    base = os.path.normpath(base)
    for c in [base] + [base + e for e in EXT] + [f'{base}/index{e}' for e in EXT]:
        if c in taken or os.path.isfile(f'{root}/{c}') and not c.startswith('..'): return c
stats = Counter(); bad = []
for p, f in dump['files'].items():
    if f.get('lang') != 'js': continue
    for i, s in zip(f.get('imports', []), f['links'].get('imports', [])):
        spec = i['spec']
        base = os.path.join(os.path.dirname(p), spec) if spec.startswith('.') else spec
        want = probe(base)
        got = (s.get('paths') or [None])[0] if s['status'] == 'exact' else None
        stats['oracle_resolved' if want else 'oracle_unresolvable'] += 1
        if want == got: stats['match'] += 1
        else: bad.append((p, i['line'], spec, s['status'], got, want))
print(dict(stats)); [print(' ', b) for b in bad[:10]]
