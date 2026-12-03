#!/usr/bin/env python3
"""Compare an offline dump to an optional import oracle and prepare manual-review JSONL."""

import argparse
from collections import Counter, defaultdict
from functools import lru_cache
import gzip
import json
from pathlib import Path
import random
import re

SEED = 42
SAMPLE_SIZES = {"resolved": 40, "candidate": 20, "ambiguous": 20, "dynamic": 20}
DYNAMIC_PATTERNS = {
    "php": {
        "variable_variable": r"\$\$|\$\s*\{\s*\$",
        "variable_member": r"->\s*\$",
        "call_user_func": r"\bcall_user_func(?:_array)?\s*\(",
        "new_variable": r"\bnew\s+\$",
    },
    "js": {
        "import_call": r"(?<![.\w])import\s*\(",
        "nonliteral_require": r"""(?<![.\w])require\s*\(\s*(?!\s|\)|['"])(?=.)"""
        r"""|(?<![.\w])require\s*\(\s*(?=['"])(?!(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*\))""",
        "bracket_call": r"\[[^\]\n]*\]\s*\(",
    },
    "python": {"getattr": r"\bgetattr\s*\(", "importlib": r"\bimportlib\b"},
    "csharp": {
        "activator": r"\bActivator\s*\.",
        "getmethod": r"\bGetMethod\s*\(",
        "dynamic_keyword": r"\bdynamic[ \t]+",
    },
}

SENSITIVE_LINE = re.compile(
    r"password|passwd|passphrase|credential|secret|token|api[-_ ]?key|private[-_ ]?key|"
    r"authorization|bearer|access[-_ ]?key|signing[-_ ]?key|encryption[-_ ]?key|"
    r"[A-Za-z][A-Za-z0-9+.-]*://[^\s/@]+:[^\s/@]+@|"
    r"BEGIN [A-Z ]*PRIVATE KEY|[A-Za-z0-9_+/-]{32,}",
    re.IGNORECASE,
)


def load_json(path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", encoding="utf8") as source:
        return json.load(source)


def ratio(numerator, denominator):
    return numerator / denominator if denominator else None


def import_metrics(files, language, oracle):
    predicted = defaultdict(Counter)
    expected = defaultdict(Counter)
    links = Counter()
    for path, file in files.items():
        facts = file.get("imports", [])
        statuses = file["links"].get("imports", [])
        if len(facts) != len(statuses):
            raise ValueError("import facts and links have different lengths")
        for fact, link in zip(facts, statuses):
            if language == "php" and fact["kind"] != "namespace":
                continue
            links[link["status"]] += 1
            if link["status"] != "exact":
                continue
            names = ()
            if language == "php":
                prefix = fact["spec"] + "\\" if fact["spec"] else ""
                names = tuple(sorted((prefix + item["name"]).lower() for item in fact["names"]))
            key = (path, fact["line"], fact["spec"], names)
            predicted[key][tuple(sorted(set(link["paths"])))] += 1
    for row in oracle["imports"]:
        names = tuple(sorted(name.lower() for name in row.get("names", [])))
        key = (row["path"], row["line"], row["spec"], names)
        expected[key][tuple(sorted(set(row["paths"])))] += 1

    exact = links["exact"]
    resolved = sum(count for outcomes in expected.values() for target, count in outcomes.items() if target)
    correct = sum(
        sum((outcomes & expected[key]).values()) for key, outcomes in predicted.items()
    )
    return {
        "exact": exact,
        "correct_exact": correct,
        "oracle_resolved": resolved,
        "oracle_unresolvable": len(oracle["imports"]) - resolved,
        "precision": ratio(correct, exact),
        "recall": ratio(correct, resolved),
        "analyzer_statuses": dict(links),
        "oracle_metadata": {key: value for key, value in oracle.items() if key != "imports"},
    }


def read_source(root, relative):
    path = root / relative
    # The dump excludes symlinks, and only paths inside the root may be revisited.
    if path.resolve() != path or not path.is_relative_to(root):
        raise ValueError("source path escaped the benchmark snapshot")
    return path.read_text(encoding="utf8")


def safe_line(text):
    return "[redacted]" if SENSITIVE_LINE.search(text) else text


def review_samples(root, files, selected, output):
    @lru_cache(maxsize=128)
    def lines(path):
        return read_source(root, path).splitlines()

    def source_line(path, line):
        source = lines(path)
        return safe_line(source[line - 1]) if 1 <= line <= len(source) else None

    def targets(edge):
        path = edge["to_path"]
        symbol = files[path]["symbols"][edge["to_symbol"]]
        line = symbol["line"]
        return {"path": path, "symbol": symbol["name"], "line": line,
                "declaration_line_text": source_line(path, line)}

    def reference(path, value, category):
        row = {"category": category, "path": path, "line": value["line"],
               "source_line_text": source_line(path, value["line"]), "target": None}
        if "to_symbol" in value:
            row.update(target=targets(value), kind=value["kind"], confidence=value["confidence"])
        else:
            row.update({key: val for key, val in value.items() if key != "line"})
        return row

    buckets = defaultdict(list)
    by_file = defaultdict(list)
    for path, file in selected.items():
        for edge in file["links"].get("edges", []):
            if edge["confidence"] in ("resolved", "candidate") and "to_symbol" in edge and edge["to_path"] != path:
                buckets[edge["confidence"]].append((path, edge))
                by_file[path].append(edge)
        for site in file["links"].get("ambiguous", []):
            buckets["ambiguous"].append((path, site))
        for site in file.get("dynamic", []):
            buckets["dynamic"].append((path, site))

    rng = random.Random(SEED)
    populations = {category: len(buckets[category]) for category in SAMPLE_SIZES}
    populations["recall_files"] = len(selected)
    counts = {}
    with output.open("w", encoding="utf8") as out:
        def emit(row):
            print(json.dumps(row, ensure_ascii=False), file=out)

        for category, limit in SAMPLE_SIZES.items():
            sample = rng.sample(buckets[category], min(limit, populations[category]))
            counts[category] = len(sample)
            for path, value in sample:
                emit(reference(path, value, category))
        recall = rng.sample(list(selected), min(10, len(selected)))
        counts["recall_files"] = len(recall)
        for path in recall:
            # Keeping line numbers for the whole file lets reviewers spot missed extraction.
            emit({"category": "recall_file", "path": path,
                  "source_lines": [safe_line(line) for line in lines(path)]})
            for edge in by_file[path]:
                emit(reference(path, edge, "recall_edge"))
            for ref in selected[path].get("refs", []):
                emit(reference(path, ref, "recall_extracted_reference"))
    return {"seed": SEED, "populations": populations, "drawn": counts}


def compare(args):
    dump = load_json(args.dump)
    root = args.project.resolve(strict=True)
    files = dump["files"]
    selected = {
        path: f for path, f in sorted(files.items()) if f["lang"] == args.language
        and not any(path.startswith(prefix.rstrip("/") + "/") for prefix in args.exclude_prefix)
    }
    patterns = DYNAMIC_PATTERNS.get(args.language)
    counts = Counter()
    reasons = Counter()
    for path, file in selected.items():
        reasons.update(item["reason"] for item in file.get("dynamic", []))
        if patterns:
            source = read_source(root, path)
            for name, pattern in patterns.items():
                counts[name] += len(re.findall(pattern, source))
    timing = {"files": len(selected), **{
        key: sum(file[key] for file in selected.values()) for key in ("bytes", "extract_ns", "link_ns")
    }}
    rates = {
        phase: {
            "seconds": timing[f"{phase}_ns"] / 1e9,
            "files_per_second": ratio(timing["files"] * 1e9, timing[f"{phase}_ns"]),
            "mb_per_second": ratio(timing["bytes"] * 1e3, timing[f"{phase}_ns"]),
        }
        for phase in ("extract", "link")
    }
    set_stats = dict(dump["file_set"])
    set_stats["taken"] = len(set_stats["taken"])
    result = {
        "language": args.language,
        "excluded_metric_prefixes": args.exclude_prefix,
        "file_set": set_stats,
        "analyzed_files": timing["files"],
        "analyzed_bytes": timing["bytes"],
        "truncated_files": sum(file.get("truncated", False) for file in selected.values()),
        "timing": rates,
        **load_json(args.rss),
        "dynamic": {"analyzer": sum(reasons.values()), "by_reason": dict(reasons),
                    "grep": dict(counts) if patterns else None, "grep_total": sum(counts.values()) if patterns else None},
        "imports": import_metrics(selected, args.language, load_json(args.oracle)) if args.oracle else None,
        "sample": review_samples(root, files, selected, args.samples),
    }
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("language", choices=("php", "js", "python", "csharp", "rust"))
    parser.add_argument("dump", type=Path)
    parser.add_argument("samples", type=Path)
    parser.add_argument("--oracle", type=Path)
    parser.add_argument("--rss", type=Path, required=True)
    parser.add_argument("--exclude-prefix", action="append", default=[])
    compare(parser.parse_args())
