#!/usr/bin/env python3
"""Usage: java_oracle.py PROJECT DUMP_JSON. Independent Java import oracle: `import a.b.C;` -> the taken file ending in /a/b/C.java whose package is a.b."""
import json, re, sys
from collections import Counter
root, dump = sys.argv[1], json.load(open(sys.argv[2]))
files = {p for p in dump['files'] if p.endswith('.java')}
pkg = {}
for p in files:
    m = re.search(r'^\s*package\s+([\w.]+)\s*;', open(f'{root}/{p}', encoding='utf-8').read(), re.M)
    pkg[p] = m.group(1) if m else ''
by = {}
for p in files:
    by.setdefault((pkg[p], p.rsplit('/', 1)[1][:-5]), []).append(p)
stats = Counter(); bad = []
for p in sorted(files):
    f = dump['files'][p]
    for imp, st in zip(f.get('imports', []), f['links'].get('imports', [])):
        spec, names = imp['spec'], [n['name'] for n in imp.get('names', [])]
        if imp.get('glob'):
            continue
        name = names[0]
        target = by.get((spec, name)) or (by.get(tuple(spec.rsplit('.', 1))) if '.' in spec else None)
        got = st.get('paths') if st['status'] == 'exact' else None
        if target:
            stats['oracle_resolved'] += 1
            if got == target: stats['correct'] += 1
            else: bad.append((p, imp['line'], spec, name, st, target))
        else:
            stats['oracle_unresolvable'] += 1
            if got: stats['extra_exact'] += 1; bad.append((p, imp['line'], spec, name, st, None))
print(dict(stats))
for b in bad[:20]: print(b)
