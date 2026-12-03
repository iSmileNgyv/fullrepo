#!/usr/bin/env python3
"""Re-check M5 judged sample rows against a new offline dump (graph_dump output).

For every judged row of a project whose sources are available, report whether the analyzer still makes the same
claim: the same edge (resolved/candidate), the same ambiguity, the same dynamic marker. Wrong claims that disappear
and correct claims that stay are what a precision fix should show. Rows whose source line changed since the
sample (`source_line_text` differs) are skipped. Also prints totals per confidence level.

usage: rejudge.py <results-dir> <project> <dump.json> <source-root> [<baseline-dump.json>]
"""

import json
import os
import sys
from collections import Counter
from pathlib import Path


VERBOSE = os.environ.get("VERBOSE")


def load(path):
    return json.load(open(path))["files"]


def totals(files):
    c = Counter()
    for f in files.values():
        links = f.get("links", {})
        for e in links.get("edges", []):
            c[e["confidence"]] += 1
            if e["confidence"] != "exact":
                c["symbol edges"] += 1
        c["ambiguous"] += len(links.get("ambiguous", []))
        c["dynamic"] += len(f.get("dynamic", []))
        c["refs"] += len(f.get("refs", []))
    return c


def claims(files, row):
    f = files.get(row["path"])
    if f is None:
        return False
    links = f.get("links", {})
    if row["category"] in ("resolved", "candidate"):
        t = row["target"]
        for e in links.get("edges", []):
            if e["line"] != row["line"] or e["to_path"] != t["path"] or e.get("to_symbol") is None:
                continue
            target = files.get(e["to_path"])
            if target and target["symbols"][e["to_symbol"]]["name"] == t["symbol"]:
                return e["confidence"]
        return False
    if row["category"] == "ambiguous":
        return any(a["line"] == row["line"] and a["name"] == row["name"] for a in links.get("ambiguous", []))
    return any(d["line"] == row["line"] for d in f.get("dynamic", []))


def main():
    results, project, dump, root = Path(sys.argv[1]), sys.argv[2], sys.argv[3], Path(sys.argv[4])
    files = load(dump)
    samples = {}
    for line in open(results / f"{project}.samples.jsonl"):
        s = json.loads(line)
        if "line" in s:
            samples.setdefault((s["category"], s["path"], s["line"]), s)
    out = Counter()
    for line in open(results / "judging.jsonl"):
        j = json.loads(line)
        if j["project"] != project or j["category"] not in ("resolved", "candidate", "ambiguous", "dynamic"):
            continue
        s = samples.get((j["category"], j["path"], j["line"]))
        if s is None:
            continue
        try:
            text = (root / j["path"]).read_text(errors="replace").splitlines()[j["line"] - 1]
        except (OSError, IndexError):
            out[(j["category"], "skipped")] += 1
            continue
        if s.get("source_line_text") is not None and text.strip() != s["source_line_text"].strip():
            out[(j["category"], "skipped")] += 1
            continue
        claim = claims(files, s)
        state = "kept" if claim else "gone"
        if claim and claim not in (True, j["category"]):
            state = f"now {claim}"
        out[(j["category"], j["verdict"], state)] += 1
        if VERBOSE and (state == "gone") == (j["verdict"] == "correct"):
            print(f"    {j['category']} {j['verdict']} {state}: {j['path']}:{j['line']} {s.get('name') or (s.get('target') or {}).get('symbol')} | {text.strip()[:90]} | {j['reason'][:110]}")
    print(f"## {project}")
    for key in sorted(out):
        print(" ", " / ".join(key), out[key])
    new = totals(files)
    if len(sys.argv) > 5:
        old = totals(load(sys.argv[5]))
        for k in ["exact", "resolved", "candidate", "ambiguous", "dynamic", "refs"]:
            print(f"  {k}: {old[k]} -> {new[k]}")
    else:
        print(" ", dict(new))


if __name__ == "__main__":
    main()
