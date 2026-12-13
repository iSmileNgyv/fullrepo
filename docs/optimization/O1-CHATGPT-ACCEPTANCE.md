# O1 — ChatGPT Acceptance Test Runbook (Native Agent 0.3.0)

Status: **Not yet executed.** This runbook prepares a real ChatGPT session against a non-production FullRepo server with O1 (`run_batch`, `get_batch`, `start_execution.waitSeconds`, `cancel_execution.batchId`) enabled via the existing FullRepo MCP connector.

---

## 1. Disposable Acceptance Project & Setup

Create a throwaway, shell-only repository (for example, `o1-acceptance-fixture`). Do **not** use production repositories, real secrets, or real credentials.

### 1.1 Exact File List and Contents

#### `README.md`
```markdown
# o1-acceptance-fixture

Disposable shell-only repository for O1 ChatGPT MCP acceptance testing.
No credentials, no production data.
```

#### `data.txt`
```text
alpha 10
beta 20
gamma 30
delta 40
epsilon 50
```

#### `scripts/fail.sh`
```sh
#!/bin/sh
echo "fail-script-stdout: about to exit 3"
echo "fail-script-stderr: controlled failure" >&2
exit 3
```

#### `scripts/slow.sh`
```sh
#!/bin/sh
echo "slow-script: start"
sleep 120
echo "slow-script: done"
```

*(Ensure `scripts/fail.sh` and `scripts/slow.sh` are executable, e.g. `chmod +x scripts/fail.sh scripts/slow.sh`, or invoke them with `sh scripts/...`.)*

### 1.2 Environment Setup (Generic)

1. **Non-production FullRepo server:** Start a non-production server built with O1 changes, with `FULLREPO_RUNNERS_ENABLED=true` and `FULLREPO_RUNNERS_NATIVE_ENABLED=true` (see [RUNNERS.md](../RUNNERS.md#server-configuration) and [MCP.md](../MCP.md#öz-kompüterinizdə-işləmək-s31-native-eksperimental)).
2. **Disposable repo:** Create and push the fixture repository above to the non-production server under a test user who has push permission.
3. **Native agent 0.3.0:** Enroll and run `fr agent` 0.3.0 against the non-production server, sharing the local fixture directory with exec enabled (`--allow-exec`). Refer to [NATIVE-AGENT.md](../NATIVE-AGENT.md) and [RUNNERS.md](../RUNNERS.md#enroll) for exact commands.
4. **ChatGPT MCP connector:** Connect ChatGPT to the non-production `/mcp` endpoint (see [MCP.md](../MCP.md#claudeai-və-chatgpt) and [AI-CODING-MCP-COMPATIBILITY.md](../AI-CODING-MCP-COMPATIBILITY.md#getting-new-tools-into-an-existing-plugin) if the connector tool list needs refreshing so `run_batch` and `get_batch` appear).
5. **Session workspace:** At the start of the ChatGPT session, ask ChatGPT to call `list_runners` (`{"repo": "<repo>"}`) and `create_workspace` (`{"repo": "<repo>", "runnerId": "<runnerId>", "project": "<project>"}`) to obtain `<workspaceId>`. After finishing all scenarios, call `destroy_workspace` (`{"repo": "<repo>", "workspaceId": "<workspaceId>"}`).

Replace `<repo>`, `<workspaceId>`, `<batchId>`, and `<executionId>` below with the actual IDs from your session.

---

## 2. Acceptance Scenarios

> **Parameter note:** In `run_batch`, stop-on-error is the default behaviour (`continueOnError` omitted or `false`). Continuing after a failing step uses the per-step boolean `continueOnError: true` (there is no top-level `stopOnError` parameter in [MCP.md](../MCP.md#workspace-və-icra-s3-eksperimental)).

### Scenario (a) — Fast Read-Only Command (Inline Completion)

**User prompt to type into ChatGPT:**
> In workspace `<workspaceId>` of repo `<repo>`, run a single read-only command `wc -l data.txt` using `start_execution` with `waitSeconds: 10` so it completes in one call. Report the exit code and output.

**Expected MCP tool call(s):**
- `start_execution`
```json
{
  "repo": "<repo>",
  "workspaceId": "<workspaceId>",
  "command": "wc -l data.txt",
  "waitSeconds": 10,
  "idempotencyKey": "o1-acc-a-1"
}
```
*(Note: `idempotencyKey` is optional on `start_execution`.)*

**Expected result:**
- Completes inline in **1 MCP call** (no follow-up `get_execution` call needed).
- Status is `completed`, `exitCode` is `0`, and `logTail` contains `5 data.txt`.

---

### Scenario (b) — `run_batch` of Ten Short Deterministic Commands

**User prompt to type into ChatGPT:**
> In workspace `<workspaceId>` of repo `<repo>`, run a single `run_batch` (with `waitSeconds: 20` and a unique `idempotencyKey`) containing these 10 short deterministic commands in order:
> 1. `echo step-01`
> 2. `wc -l data.txt`
> 3. `wc -w data.txt`
> 4. `cat data.txt`
> 5. `head -n 2 data.txt`
> 6. `tail -n 2 data.txt`
> 7. `echo step-07`
> 8. `wc -c README.md`
> 9. `grep -c 0 data.txt`
> 10. `echo step-10-done`
>
> Report the batch status and each step's `executionId`, `exitCode`, and output tail.

**Expected MCP tool call(s):**
- `run_batch`
```json
{
  "repo": "<repo>",
  "workspaceId": "<workspaceId>",
  "idempotencyKey": "o1-acc-b-1",
  "waitSeconds": 20,
  "steps": [
    { "name": "s01", "command": "echo step-01" },
    { "name": "s02", "command": "wc -l data.txt" },
    { "name": "s03", "command": "wc -w data.txt" },
    { "name": "s04", "command": "cat data.txt" },
    { "name": "s05", "command": "head -n 2 data.txt" },
    { "name": "s06", "command": "tail -n 2 data.txt" },
    { "name": "s07", "command": "echo step-07" },
    { "name": "s08", "command": "wc -c README.md" },
    { "name": "s09", "command": "grep -c 0 data.txt" },
    { "name": "s10", "command": "echo step-10-done" }
  ]
}
```
- *(If still `running` after 20s, follow up with `get_batch`: `{"repo": "<repo>", "batchId": "<batchId>", "waitSeconds": 20}`.)*

**Expected result:**
- Executed with **1 `run_batch` call** (and **1 write approval** if ChatGPT prompts for writes).
- Batch status is `completed`.
- All 10 steps have status `completed`, `exitCode: 0`, distinct `executionId` values, `durationMs`, and expected deterministic output tails in order. Save one `executionId` (e.g., step 4 `cat data.txt`) for Scenario (e).

---

### Scenario (c) — Controlled Failure: Stop-on-Error (`continueOnError: false`) Then Continue (`continueOnError: true`)

#### (c1) Stop-on-Error (default / `continueOnError: false`)

**User prompt to type into ChatGPT:**
> In workspace `<workspaceId>` of repo `<repo>`, run a `run_batch` with `waitSeconds: 20` and a unique `idempotencyKey` with 3 steps where failures stop the batch (`continueOnError: false`):
> 1. `echo before-fail`
> 2. `sh scripts/fail.sh`
> 3. `echo must-not-run`
>
> Report the batch status and every step's status and exit code.

**Expected MCP tool call(s):**
- `run_batch`
```json
{
  "repo": "<repo>",
  "workspaceId": "<workspaceId>",
  "idempotencyKey": "o1-acc-c1-1",
  "waitSeconds": 20,
  "steps": [
    { "name": "before", "command": "echo before-fail", "continueOnError": false },
    { "name": "fail", "command": "sh scripts/fail.sh", "continueOnError": false },
    { "name": "after", "command": "echo must-not-run", "continueOnError": false }
  ]
}
```

**Expected result:**
- Batch status is `failed`.
- Step 1: `completed`, `exitCode: 0`.
- Step 2: `failed`, `exitCode: 3`.
- Step 3: `skipped` (never started; no `executionId`).

#### (c2) Continue-on-Error (`continueOnError: true`)

**User prompt to type into ChatGPT:**
> Now run the same 3-step `run_batch` in workspace `<workspaceId>` of repo `<repo>` with a new `idempotencyKey` and `waitSeconds: 20`, but set `continueOnError: true` on the failing step (`sh scripts/fail.sh`) so step 3 still runs. Report the batch status and every step's status and exit code.

**Expected MCP tool call(s):**
- `run_batch`
```json
{
  "repo": "<repo>",
  "workspaceId": "<workspaceId>",
  "idempotencyKey": "o1-acc-c2-1",
  "waitSeconds": 20,
  "steps": [
    { "name": "before", "command": "echo before-fail" },
    { "name": "fail", "command": "sh scripts/fail.sh", "continueOnError": true },
    { "name": "after", "command": "echo must-run-after-fail" }
  ]
}
```

**Expected result:**
- Step 1: `completed`, `exitCode: 0`.
- Step 2: `failed`, `exitCode: 3` (error recorded, batch continues).
- Step 3: `completed`, `exitCode: 0`, output contains `must-run-after-fail`.
- Batch completes (`completed`) without skipping step 3.

---

### Scenario (d) — Start Slow Batch Then Cancel

**User prompt to type into ChatGPT (Part 1 — start):**
> In workspace `<workspaceId>` of repo `<repo>`, start a `run_batch` with `waitSeconds: 2` and a unique `idempotencyKey` containing:
> 1. `sh scripts/slow.sh`
> 2. `echo never-after-cancel`
>
> Return the `batchId` and current status immediately once the call returns.

**Expected MCP tool call (Part 1):**
- `run_batch`
```json
{
  "repo": "<repo>",
  "workspaceId": "<workspaceId>",
  "idempotencyKey": "o1-acc-d-1",
  "waitSeconds": 2,
  "steps": [
    { "name": "slow", "command": "sh scripts/slow.sh" },
    { "name": "after-slow", "command": "echo never-after-cancel" }
  ]
}
```

**User prompt to type into ChatGPT (Part 2 — cancel & verify):**
> Cancel batch `<batchId>` in repo `<repo>` using `cancel_execution` with `batchId`, then call `get_batch` to confirm the final batch and step statuses.

**Expected MCP tool calls (Part 2):**
- `cancel_execution`
```json
{
  "repo": "<repo>",
  "batchId": "<batchId>"
}
```
- `get_batch`
```json
{
  "repo": "<repo>",
  "batchId": "<batchId>",
  "waitSeconds": 5
}
```

**Expected result:**
- Part 1 returns `batchId` with batch status `running`, step 1 `running`, step 2 `pending`.
- Part 2 cancels the running `sleep 120` process promptly; `get_batch` reports batch status `cancelled`, step 1 `cancelled`, and step 2 `skipped` (never started).

---

### Scenario (e) — Retrieve Full Output of One Execution

**User prompt to type into ChatGPT:**
> For execution `<executionId>` (from Scenario b, step 4 `cat data.txt`, or Scenario c1, step 2 `sh scripts/fail.sh`) in repo `<repo>`, call `get_execution` and `get_execution_logs` (for `stdout` and, if applicable, `stderr`) to retrieve its full output and metadata.

**Expected MCP tool call(s):**
- `get_execution`
```json
{
  "repo": "<repo>",
  "executionId": "<executionId>"
}
```
- `get_execution_logs`
```json
{
  "repo": "<repo>",
  "executionId": "<executionId>",
  "stream": "stdout"
}
```
- *(Optional for `stderr` on `scripts/fail.sh`:)*
```json
{
  "repo": "<repo>",
  "executionId": "<executionId>",
  "stream": "stderr"
}
```
*(For native outputs exceeding the 1 MiB log store cap, `read_execution_output` with `{"repo": "<repo>", "executionId": "<executionId>", "stream": "stdout", "offset": 0, "length": 131072}` is also available per [MCP.md](../MCP.md#öz-kompüterinizdə-işləmək-s31-native-eksperimental).)*

**Expected result:**
- `get_execution` returns `status`, `exitCode`, `batchId`, and `batchStep` for that step.
- `get_execution_logs` returns the full `stdout` (all 5 lines of `data.txt`, or `fail-script-stdout: about to exit 3`) and, if queried on `fail.sh`, `stderr` (`fail-script-stderr: controlled failure`).

---

## 3. Real-Session Measurement Table

> **Measurement rule:** Approval prompt counts and client-side latency **must be measured directly during the real ChatGPT session** (e.g., stopwatch from prompt submit to final response, plus counting visible ChatGPT tool-approval dialogs and server `mcp.call` audit rows with `durationMs`). Do **not** infer or extrapolate these numbers from the local benchmarks in [O1-REPORT.md](O1-REPORT.md#5-benchmark-local-controlled).

Session metadata (fill in during test):
- Date / UTC time: `TBD`
- ChatGPT client / model: `TBD`
- Non-production server commit / build: `TBD`
- Native agent version: `0.3.0` (`TBD` OS)
- Audit log `mcp.call` cross-check: `TBD`

| Step | Scenario | MCP Calls | Approval Prompts | Client-Side Latency (s) | Pass / Fail | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| Setup | `list_runners` + `create_workspace` | | | | | |
| (a) | Fast read-only `start_execution` (`waitSeconds`) | | | | | |
| (b) | `run_batch` of 10 short commands | | | | | |
| (c1) | Controlled failure (`continueOnError: false`) | | | | | |
| (c2) | Controlled failure (`continueOnError: true`) | | | | | |
| (d) | Start slow batch + `cancel_execution` + `get_batch` | | | | | |
| (e) | `get_execution` + `get_execution_logs` full output | | | | | |
| Teardown | `destroy_workspace` | | | | | |
| **Total** | | | | | | |
