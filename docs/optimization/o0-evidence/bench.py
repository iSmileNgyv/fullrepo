"""O0 local MCP efficiency micro-benchmark. Talks only to the throwaway bench server on 127.0.0.1:18499."""
import base64, json, os, statistics, sys, time, urllib.request, uuid

HERE = os.path.dirname(os.path.abspath(__file__))
TOKEN = open(os.path.join(HERE, "token")).read().strip()
AUTH = "Basic " + base64.b64encode(f"bench@local.test:{TOKEN}".encode()).decode()
URL = "http://127.0.0.1:18499/mcp"
calls = 0
results = {}


def rpc(method, params=None, version="2025-06-18"):
    global calls
    calls += 1
    body = {"jsonrpc": "2.0", "id": calls, "method": method}
    if params is not None:
        body["params"] = params
    data = json.dumps(body).encode()
    req = urllib.request.Request(URL, data=data, method="POST", headers={
        "authorization": AUTH, "content-type": "application/json",
        "accept": "application/json, text/event-stream", "mcp-protocol-version": version})
    t = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            raw = r.read()
            status = r.status
    except urllib.error.HTTPError as e:
        raw, status = e.read(), e.code
    ms = (time.perf_counter() - t) * 1000
    return status, raw, ms, len(data)


def tool(name, args):
    status, raw, ms, sent = rpc("tools/call", {"name": name, "arguments": args})
    doc = json.loads(raw)
    res = doc.get("result", {})
    sc = res.get("structuredContent")
    if sc is None:
        try:
            sc = json.loads(res["content"][0]["text"])
        except Exception:
            sc = res
    if res.get("isError") or "error" in doc:
        print("  !", name, (res.get("content") or [{}])[0].get("text", doc.get("error"))[:200], file=sys.stderr)
    return sc, ms, len(raw), sent


def stats(xs):
    xs = sorted(xs)
    return {"n": len(xs), "p50": round(statistics.median(xs), 1),
            "p90": round(xs[int(len(xs) * 0.9) - 1], 1), "max": round(xs[-1], 1)}


# 1. Handshake and catalogue
s, raw, ms, _ = rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": {"name": "o0-bench", "version": "0"}})
results["initialize"] = {"ms": round(ms, 1), "bytes": len(raw)}
s, raw, ms, _ = rpc("tools/list", {})
tools = json.loads(raw)["result"]["tools"]
results["tools_list"] = {"ms": round(ms, 1), "bytes": len(raw), "tools": len(tools),
                         "readOnly": sum(t["annotations"]["readOnlyHint"] for t in tools),
                         "write": sum(not t["annotations"]["readOnlyHint"] for t in tools)}

# 2. Bare round trip (auth + rate-limit row + JSON-RPC), and an authorised tool round trip
results["ping"] = stats([rpc("ping")[2] for _ in range(50)])
results["list_repositories"] = stats([tool("list_repositories", {})[1] for _ in range(30)])

# 3. Seed the repository: 20 files in one atomic commit
tool("create_branch", {"repo": "bench", "branchName": "main"})
files = [{"path": f"src/mod{i}.py", "action": "upsert",
          "content": "".join(f"def f{i}_{j}(x):\n    return x + {j}\n\n" for j in range(40))} for i in range(20)]
sc, ms, size, sent = tool("commit_files", {"repo": "bench", "branch": "main", "message": "seed", "changes": files})
results["commit_files_20"] = {"ms": round(ms, 1), "requestBytes": sent, "responseBytes": size}

# 4. Five reads: one by one vs one batch
one = [tool("read_file", {"repo": "bench", "path": f"src/mod{i}.py"}) for i in range(5)]
batch = tool("read_files", {"repo": "bench", "files": [{"path": f"src/mod{i}.py"} for i in range(5)]})
results["read_5_files"] = {"separate": {"calls": 5, "ms": round(sum(x[1] for x in one), 1), "bytes": sum(x[2] for x in one)},
                           "read_files": {"calls": 1, "ms": round(batch[1], 1), "bytes": batch[2]}}

# 5. Native session
runners, *_ = tool("list_runners", {"repo": "bench"})
runner = next(r for r in runners["runners"] if r.get("status") == "online")
t0 = time.perf_counter()
ws, ms, *_ = tool("create_workspace", {"repo": "bench", "runnerId": runner["id"], "project": "benchproj",
                                       "idempotencyKey": str(uuid.uuid4())})
wid = ws["id"]
while ws["status"] == "creating":
    ws, *_ = tool("get_workspace", {"repo": "bench", "workspaceId": wid})
results["create_session_ms"] = round((time.perf_counter() - t0) * 1000, 1)


def run(command, wait=20, **extra):
    """start_execution + get_execution(waitSeconds) until it ends. Returns (calls, wall ms, final)."""
    n = 0
    t = time.perf_counter()
    ex, *_ = tool("start_execution", {"repo": "bench", "workspaceId": wid, "command": command,
                                      "idempotencyKey": str(uuid.uuid4()), **extra}); n += 1
    while ex["status"] == "running":
        ex, *_ = tool("get_execution", {"repo": "bench", "executionId": ex["id"], "waitSeconds": wait}); n += 1
    return n, (time.perf_counter() - t) * 1000, ex


# 5a. Execution start-to-result latency of a no-op command
noop = [run("true") for _ in range(10)]
results["noop_execution"] = {"callsEach": noop[0][0], "wall": stats([x[1] for x in noop]),
                             "serverDurationMs": stats([x[2]["durationMs"] or 0 for x in noop])}

# 5b. Ten small inspection commands: step by step vs one script
cmds = ["pwd", "ls -la", "uname -a", "df -h .", "python3 --version", "git --version || true",
        "whoami", "date", "env | wc -l", "wc -l src/*.py 2>/dev/null || ls"]
t = time.perf_counter(); steps = [run(c) for c in cmds]
step_ms = (time.perf_counter() - t) * 1000
script = " ; ".join(f"echo '### {c}'; {c}" for c in cmds)
c1, ms1, ex1 = run(script)
results["ten_commands"] = {"stepByStep": {"mcpCalls": sum(x[0] for x in steps), "wallMs": round(step_ms, 1)},
                           "oneScript": {"mcpCalls": c1, "wallMs": round(ms1, 1), "logTailChars": len(ex1.get("logTail", ""))}}

# 5c. Polling: a 6 s command with waitSeconds=0 polling every 0.5 s vs long poll
n0 = 0
ex, *_ = tool("start_execution", {"repo": "bench", "workspaceId": wid, "command": "sleep 6",
                                  "idempotencyKey": str(uuid.uuid4())}); n0 += 1
while ex["status"] == "running":
    time.sleep(0.5)
    ex, *_ = tool("get_execution", {"repo": "bench", "executionId": ex["id"]}); n0 += 1
nl, msl, _ = run("sleep 6", wait=20)
results["poll_6s_command"] = {"shortPoll500ms": n0, "longPoll20s": nl}

# 5d. Concurrency: a second start in the same session while one runs
ex, *_ = tool("start_execution", {"repo": "bench", "workspaceId": wid, "command": "sleep 3", "idempotencyKey": str(uuid.uuid4())})
s, raw, *_ = rpc("tools/call", {"name": "start_execution", "arguments": {"repo": "bench", "workspaceId": wid,
                                 "command": "true", "idempotencyKey": str(uuid.uuid4())}})
results["second_start_same_session"] = json.loads(raw)["result"]["content"][0]["text"][:120]
tool("get_execution", {"repo": "bench", "executionId": ex["id"], "waitSeconds": 10})

# 5e. Large output: 300 KB on stdout, then read it back through logs pages
nl, msl, ex = run("python3 -c \"print('x'*99 + chr(10), end='') \nfor _ in range(3000): print('y'*99)\"")
pages, after, total = 0, 0, 0
while True:
    lg, ms, size, _ = tool("get_execution_logs", {"repo": "bench", "executionId": ex["id"], "after": after, "limit": 20})
    pages += 1; total += size
    if lg.get("nextAfter") is None or not lg["entries"]:
        break
    after = lg["nextAfter"]
results["output_300kb"] = {"logTailChars": len(ex.get("logTail", "")), "logsCalls": pages, "logsBytes": total,
                           "logBytes": ex.get("logBytes")}

# 5f. Idempotent retry returns the same execution
key = str(uuid.uuid4())
a, *_ = tool("start_execution", {"repo": "bench", "workspaceId": wid, "command": "true", "idempotencyKey": key})
tool("get_execution", {"repo": "bench", "executionId": a["id"], "waitSeconds": 5})
b, *_ = tool("start_execution", {"repo": "bench", "workspaceId": wid, "command": "true", "idempotencyKey": key})
results["idempotent_retry_same_id"] = a["id"] == b["id"]

tool("destroy_workspace", {"repo": "bench", "workspaceId": wid})
results["total_mcp_calls"] = calls
print(json.dumps(results, indent=1))
