"""O1 local benchmark: ten short commands three ways, against the throwaway bench server only.

A: start_execution + get_execution(waitSeconds) per command (the pre-O1 flow)
B: start_execution(waitSeconds) per command (O1 fast results)
C: one run_batch with ten steps (O1 batch)
"""
import base64, json, os, statistics, sys, time, urllib.request, uuid

HERE = os.path.dirname(os.path.abspath(__file__))
TOKEN = open(os.path.join(HERE, "token")).read().strip()
AUTH = "Basic " + base64.b64encode(f"bench@local.test:{TOKEN}".encode()).decode()
URL = "http://127.0.0.1:18499/mcp"
PROJ = os.path.join(HERE, "proj")
REPS = int(sys.argv[1]) if len(sys.argv) > 1 else 5


class Meter:
    def __init__(self):
        self.calls = self.writes = self.sent = self.received = 0

    def tool(self, name, args, write):
        self.calls += 1
        self.writes += write
        body = json.dumps({"jsonrpc": "2.0", "id": self.calls, "method": "tools/call",
                           "params": {"name": name, "arguments": {"repo": "bench", **args}}}).encode()
        request = urllib.request.Request(URL, data=body, method="POST", headers={
            "authorization": AUTH, "content-type": "application/json", "accept": "application/json",
            "mcp-protocol-version": "2025-06-18"})
        with urllib.request.urlopen(request, timeout=60) as response:
            raw = response.read()
        self.sent += len(body)
        self.received += len(raw)
        result = json.loads(raw)["result"]
        assert not result.get("isError"), result
        return result["structuredContent"]


def session(meter):
    runners = meter.tool("list_runners", {}, False)
    runner = next(r for r in runners["runners"] if r["status"] == "online")
    ws = meter.tool("create_workspace", {"runnerId": runner["id"], "project": "benchproj",
                                         "idempotencyKey": str(uuid.uuid4())}, True)
    while ws["status"] == "creating":
        ws = meter.tool("get_workspace", {"workspaceId": ws["id"]}, False)
    return ws["id"]


def commands(tag):
    return [f"echo {tag}-{n} >> order.txt" for n in range(1, 11)]


def a(meter, ws, tag):
    durations = []
    for command in commands(tag):
        ex = meter.tool("start_execution", {"workspaceId": ws, "command": command,
                                            "idempotencyKey": str(uuid.uuid4())}, True)
        while ex["status"] == "running":
            ex = meter.tool("get_execution", {"executionId": ex["id"], "waitSeconds": 20}, False)
        assert ex["exitCode"] == 0, ex
        durations.append(ex["durationMs"] or 0)
    return durations


def b(meter, ws, tag):
    durations = []
    for command in commands(tag):
        ex = meter.tool("start_execution", {"workspaceId": ws, "command": command, "waitSeconds": 5,
                                            "idempotencyKey": str(uuid.uuid4())}, True)
        while ex["status"] == "running":
            ex = meter.tool("get_execution", {"executionId": ex["id"], "waitSeconds": 20}, False)
        assert ex["exitCode"] == 0, ex
        durations.append(ex["durationMs"] or 0)
    return durations


def c(meter, ws, tag):
    batch = meter.tool("run_batch", {"workspaceId": ws, "waitSeconds": 20, "idempotencyKey": str(uuid.uuid4()),
                                     "steps": [{"command": command} for command in commands(tag)]}, True)
    while batch["status"] == "running":
        batch = meter.tool("get_batch", {"batchId": batch["id"], "waitSeconds": 20}, False)
    assert batch["status"] == "completed", batch
    return [step["durationMs"] or 0 for step in batch["steps"]]


results = {}
setup = Meter()
ws = session(setup)
for name, run in [("A", a), ("B", b), ("C", c)]:
    rows = []
    for rep in range(REPS):
        tag = f"{name}{rep}"
        path = os.path.join(PROJ, "order.txt")
        if os.path.exists(path):
            os.remove(path)
        meter = Meter()
        started = time.perf_counter()
        durations = run(meter, ws, tag)
        wall = (time.perf_counter() - started) * 1000
        lines = open(path).read().split()
        correct = lines == [f"{tag}-{n}" for n in range(1, 11)]
        rows.append({"calls": meter.calls, "writes": meter.writes, "wallMs": wall, "requestBytes": meter.sent,
                     "responseBytes": meter.received, "execMs": sum(durations), "correct": correct})
    med = lambda key: round(statistics.median(row[key] for row in rows), 1)
    results[name] = {"reps": REPS, "calls": med("calls"), "writeCalls": med("writes"), "wallMsMedian": med("wallMs"),
                     "wallMsMin": round(min(r["wallMs"] for r in rows), 1),
                     "wallMsMax": round(max(r["wallMs"] for r in rows), 1),
                     "requestBytes": med("requestBytes"), "responseBytes": med("responseBytes"),
                     "agentExecMsMedian": med("execMs"),
                     "overheadMsMedian": round(med("wallMs") - med("execMs"), 1),
                     "allCorrect": all(r["correct"] for r in rows)}
setup.tool("destroy_workspace", {"workspaceId": ws}, True)
print(json.dumps(results, indent=1))
