#!/usr/bin/env python3
"""M5 section 4: same task, same model/prompt/budget; mode A = Smart Search tools, mode B = A + graph tools.

Runs `claude -p` with only the FullRepo MCP server, records tokens/cost/duration/tool calls/bytes and scores the
answer against the independent ground truth in tasks.json.
"""
import argparse, json, os, re, subprocess, tempfile, time, urllib.request

SEARCH = ["search", "get_file_outline", "read_file", "get_tree"]
GRAPH = ["get_repo_map", "get_dependencies", "find_references", "get_impact"]
MODES = {"search": SEARCH, "graph": SEARCH + GRAPH}

PROMPT = """You are a software engineer working on the repository `{repo}` that is hosted in FullRepo; use the
`fullrepo` MCP tools (repo key: `{repo}`, default branch) to read it. You have no other access to the code.

Task: {question}

Be precise: list only places that really must be updated, and list every one of them. If something depends on
runtime/dynamic dispatch and you cannot be sure, put it under "uncertain" instead of "sites".
End your reply with exactly one fenced ```json block of the form
{{"sites": [{{"path": "repo/relative/path", "symbol": "enclosing function or method", "line": 123}}],
  "uncertain": [{{"path": "...", "line": 1, "reason": "..."}}]}}"""


def tool_names(url, pat):
    req = urllib.request.Request(
        url + "/mcp",
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).encode(),
        headers={"Authorization": f"Bearer {pat}", "Content-Type": "application/json",
                 "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-06-18"})
    body = urllib.request.urlopen(req, timeout=30).read().decode()
    if body.lstrip().startswith("event:") or "data:" in body[:20]:
        body = next(l[5:] for l in body.splitlines() if l.startswith("data:"))
    return [t["name"] for t in json.loads(body)["result"]["tools"]]


def norm(path):
    return path.strip().lstrip("./").lstrip("/")


def answer(text):
    blocks = re.findall(r"```json\s*(\{.*?\})\s*```", text or "", re.S)
    if not blocks:
        return None
    try:
        return json.loads(blocks[-1])
    except json.JSONDecodeError:
        return None


def score(task, ans):
    if ans is None:
        return {"parsed": False, "recall": 0.0, "precision": 0.0, "fp": None, "decoys": None, "success": False}
    truth = task["groundTruth"]
    # The changed declaration itself is the premise, and import lines need no edit: neither is required.
    required = [g for g in truth if g.get("kind") not in ("import", "definition")]
    given = [(norm(i.get("path", "")), int(i.get("line") or 0)) for i in ans.get("sites", []) + ans.get("uncertain", [])
             if isinstance(i, dict)]
    def hit(g, item):
        return norm(g["path"]) == item[0] and abs(int(g["line"]) - item[1]) <= 2
    found = [g for g in required if any(hit(g, i) for i in given)]
    fp = [i for i in given if not any(hit(g, i) for g in truth)]
    decoy_paths = {norm(d["path"]) for d in task.get("must_not_include", [])}
    decoys = [i for i in fp if i[0] in decoy_paths]
    correct = len(given) - len(fp)
    return {"parsed": True, "recall": len(found) / len(required), "precision": correct / len(given) if given else 0.0,
            "fp": len(fp), "fpItems": fp, "decoys": len(decoys), "missed": [(g["path"], g["line"]) for g in required if g not in found],
            "success": len(found) == len(required) and not fp}


def run(task, mode, rep, a, all_tools):
    allowed = [f"mcp__fullrepo__{t}" for t in MODES[mode]]
    denied = [f"mcp__fullrepo__{t}" for t in all_tools if t not in MODES[mode]]
    with tempfile.TemporaryDirectory() as cwd:
        cfg = os.path.join(cwd, "mcp.json")
        with open(cfg, "w") as f:
            json.dump({"mcpServers": {"fullrepo": {"type": "http", "url": a.url + "/mcp",
                                                   "headers": {"Authorization": f"Bearer {a.pat}"}}}}, f)
        os.chmod(cfg, 0o600)
        cmd = ["claude", "-p", PROMPT.format(repo=a.repos[task["repo"]], question=task["question"]),
               "--model", a.model, "--effort", a.effort, "--tools", "", "--strict-mcp-config", "--mcp-config", cfg,
               "--allowedTools", *allowed, "--disallowedTools", *denied, "--setting-sources", "project",
               "--output-format", "stream-json", "--verbose", "--max-budget-usd", str(a.budget),
               "--no-session-persistence"]
        start = time.time()
        proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=a.timeout)
        wall = time.time() - start
    calls, result_bytes, final, pending = {}, 0, {}, {}
    for line in proc.stdout.splitlines():
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        msg = ev.get("message") or {}
        for part in msg.get("content") or [] if isinstance(msg.get("content"), list) else []:
            if part.get("type") == "tool_use":
                name = part["name"].removeprefix("mcp__fullrepo__")
                calls[name] = calls.get(name, 0) + 1
            elif part.get("type") == "tool_result":
                content = part.get("content")
                result_bytes += len(json.dumps(content) if not isinstance(content, str) else content)
        if ev.get("type") == "result":
            final = ev
    usage = final.get("usage") or {}
    rec = {"task": task["id"], "mode": mode, "rep": rep, "model": a.model, "effort": a.effort, "budgetUsd": a.budget,
           "exit": proc.returncode, "subtype": final.get("subtype"), "isError": final.get("is_error"),
           "durationMs": final.get("duration_ms"), "wallS": round(wall, 1), "turns": final.get("num_turns"),
           "costUsd": final.get("total_cost_usd"), "inputTokens": usage.get("input_tokens"),
           "outputTokens": usage.get("output_tokens"), "cacheReadTokens": usage.get("cache_read_input_tokens"),
           "cacheCreationTokens": usage.get("cache_creation_input_tokens"), "toolCalls": sum(calls.values()),
           "callsByTool": calls, "toolResultBytes": result_bytes}
    rec.update(score(task, answer(final.get("result"))))
    rec["answerText"] = (final.get("result") or "")[-4000:]
    if proc.returncode and not final:
        rec["stderr"] = proc.stderr[-2000:]
    return rec


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--tasks", required=True)
    p.add_argument("--url", required=True)
    p.add_argument("--pat-file", required=True)
    p.add_argument("--repos", required=True, help="lang=repoKey,...")
    p.add_argument("--out", required=True)
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--model", default="sonnet")
    p.add_argument("--effort", default="medium")
    p.add_argument("--budget", type=float, default=2.0)
    p.add_argument("--timeout", type=int, default=1200)
    p.add_argument("--only", default="")
    a = p.parse_args()
    a.pat = open(a.pat_file).read().strip()
    a.repos = dict(kv.split("=", 1) for kv in a.repos.split(","))
    tasks = [t for t in json.load(open(a.tasks)) if not a.only or t["id"] in a.only.split(",")]
    all_tools = tool_names(a.url, a.pat)
    done = set()
    if os.path.exists(a.out):
        done = {(r["task"], r["mode"], r["rep"]) for r in map(json.loads, open(a.out))}
    # Interleave modes so drift (server cache, API latency) affects both equally.
    for rep in range(1, a.runs + 1):
        for task in tasks:
            for mode in (("search", "graph") if rep % 2 else ("graph", "search")):
                if (task["id"], mode, rep) in done:
                    continue
                rec = run(task, mode, rep, a, all_tools)
                with open(a.out, "a") as f:
                    f.write(json.dumps(rec) + "\n")
                print(f'{rec["task"]} {mode} #{rep}: success={rec["success"]} recall={rec["recall"]:.2f} '
                      f'fp={rec["fp"]} cost=${rec["costUsd"]} calls={rec["toolCalls"]} bytes={rec["toolResultBytes"]}',
                      flush=True)


if __name__ == "__main__":
    main()
