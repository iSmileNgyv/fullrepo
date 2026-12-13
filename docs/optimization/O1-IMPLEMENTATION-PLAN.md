# O1 — Batch execution and start-and-wait: implementation plan

Status: proposed, awaiting approval. Scope: server and MCP only; no runner protocol change, no agent release.
Evidence: [O0-EFFICIENCY-BASELINE.md](O0-EFFICIENCY-BASELINE.md) §2–3.

## 1. Goal and non-goals

**Goal:** an AI client runs an ordered list of shell commands in one workspace with **one write call and one
confirmation**, and gets **per-step** structured results. A short command or batch returns its result in the same
call.

**Non-goals:**
- parallel steps;
- DAGs, conditions or variables;
- retries;
- a new language;
- services (O5) and artifact manifests (O8, which plugs into the step schema later);
- web UI (a follow-up may show batches on the execution pages).

## 2. Design decision

Steps are run **by the server**, one after another, each as an **ordinary execution row**. The alternative was a
generated wrapper script that parses markers from output. It was rejected for three reasons:
- it would trust command output for exit codes;
- per-step timing is not portable (BSD `date` has no `%N`);
- per-step re-authorisation and cancellation would be impossible.

Because steps are ordinary executions:
- logs, `get_execution_logs`, `read_execution_output`, cancellation, recovery, audit, retention and S5 checkpoint
  `verified.executions` all work unchanged;
- the agent sees the same `exec.run` jobs it sees today, so 0.3.x agents work.

## 3. Data model

Add to `cli/crates/fullrepo-server/src/runners/schema.sql` (idempotent, additive; an older server ignores it):

```sql
-- O1: batches of sequential steps; each started step is an ordinary execution.
CREATE TABLE IF NOT EXISTS fullrepo_execution_batches (
    id              varchar(40) PRIMARY KEY,            -- new_id("bat")
    workspace_id    varchar(40) NOT NULL REFERENCES fullrepo_workspaces(id) ON DELETE CASCADE,
    user_id         bigint NOT NULL REFERENCES fullrepo_users(id),
    token_id        bigint,                             -- caller's PAT/task token; re-checked per step
    status          varchar(16) NOT NULL CHECK (status IN
                        ('running','completed','failed','cancelled','interrupted')),
    steps           jsonb NOT NULL,                     -- redacted step specs (no env values)
    current_step    integer NOT NULL DEFAULT 0,         -- index of the step running or next to start
    idempotency_key varchar(100) NOT NULL,
    cancel_requested_at timestamp,
    error           varchar(600),
    created_at      timestamp NOT NULL,
    finished_at     timestamp
);
-- One batch at a time per workspace (a batch also holds the one-execution slot while it runs).
CREATE UNIQUE INDEX IF NOT EXISTS execution_batches_running_idx
    ON fullrepo_execution_batches (workspace_id) WHERE status='running';
CREATE UNIQUE INDEX IF NOT EXISTS execution_batches_idempotency_idx
    ON fullrepo_execution_batches (workspace_id, idempotency_key);
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS batch_id varchar(40);
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS batch_step integer;
CREATE INDEX IF NOT EXISTS executions_batch_idx ON fullrepo_executions (batch_id) WHERE batch_id IS NOT NULL;
```

**Env values:** they are held **in memory only**, by the driver task, for the batch's lifetime: a
`HashMap<batch_id, BTreeMap<String,String>>` in `AppState.runners`.
- Only the names are stored (`env_names`, as today).
- After a server restart the values are gone. A batch that used `env` and has steps left becomes `interrupted` with
  error `env_lost_on_restart`.
- It is never re-run with missing values.

**Retention:** add `DELETE FROM fullrepo_execution_batches WHERE finished_at < cutoff` to `runners::retain`
(`runners.rs:1595`).

## 4. REST API (`src/runners/workspaces/batch.rs`, new module)

Routes, added in `runners/workspaces.rs:42-79`:

| Method | Path | Access | Handler |
| --- | --- | --- | --- |
| POST | `/api/repositories/{key}/workspaces/{id}/batches` | Push | `batch::start` |
| GET | `/api/repositories/{key}/batches/{batchId}?waitSeconds=` | Read | `batch::read` |
| POST | `/api/repositories/{key}/batches/{batchId}/cancel` | Push | `batch::cancel` |

### 4.1 `POST …/batches` body

```json
{
  "idempotencyKey": "string, 1-100, required",
  "steps": [
    {
      "name": "build",                       // optional, 1-80 chars, default "step N"
      "command": "cargo build -p fullrepo-server",
      "workingDirectory": "cli",             // optional, same rules as start_execution
      "timeoutSeconds": 900,                 // optional, same bounds as start_execution (600 sandbox / 86400 native)
      "continueOnError": false,              // optional; default false = stop the batch on non-zero exit
      "tailLines": 20                        // optional 0-200; lines of output kept in the summary
    }
  ],
  "env": {"NAME": "value"},                  // optional, applies to every step; same limits as start_execution
  "maxOutputBytes": 1048576,                 // optional, per step, as start_execution
  "waitSeconds": 0                           // optional 0-20: answer when the batch ends or the wait is over
}
```

**Validation:** 1–20 steps; every step's command 1–16,384 bytes, no NUL; total command bytes ≤ 64 KiB; env via the
existing `check_env`; `check_key`.

**Admission** (one transaction, mirroring `start`, `workspaces.rs:1132-1198`):
1. `usable(…, Access::Push)`. For native: `native::check_exec(&state, &workspace, false)`.
2. `lock_token_owner(user)`.
3. Workspace `ready AND expires_at>now FOR SHARE`.
4. The idempotency hit returns the existing batch (200).
5. The rate check counts **one** start against `max_executions_per_minute` at creation. Steps started by the driver
   are not counted again, because they were authorised as a whole. Abuse is bounded by 20 steps per batch and one
   running batch per workspace.
6. Refuse with `409 execution_running` if any execution or batch is running in the workspace.
7. Insert the batch with `status='running'`.
8. Audit `batch.start` with `{workspaceId, batchId, steps:n, envNames}`.

Commit, spawn the driver (§5), then wait up to `waitSeconds` (300 ms poll, as `execution`). Return `201` with the
batch view (§4.3).

### 4.2 Driver (`batch::drive(state, batch_id)`, tokio task)

Loop:
1. Load the batch `FOR UPDATE`. If it is not `running`, stop.
2. If `cancel_requested_at` is set and no step is running: status `cancelled`, stop.
3. **Re-check, per step:**
   - the token is still valid: new helper `auth::token_active(pool, token_id) -> bool`, reusing the lineage and
     expiry predicate of `auth.rs:255-260`;
   - the user is active;
   - `authorized(pool, user, key, Access::Push)`, where the `User` is rebuilt from the stored ids
     (new `auth::user_by_ids`);
   - `usable(…)`;
   - native `check_exec`.

   On failure: status `failed`, error `step_not_allowed: <reason>`. Nothing more starts.
4. Start step `current_step` through the extracted function `start_inner` (§6), with
   `idempotency_key = "{batch.idempotency_key}#{index}"`, `batch_id` and `batch_step` set.
   - The step's own idempotency key means a driver restarted after a crash **cannot start the same step twice**: the
     insert hits `executions_idempotency_idx` and the existing execution is used.
5. Wait for the step to end: poll `fullrepo_executions.status` every 300 ms. A completed step's row is final.
6. Decide:

   | Step outcome | Batch action |
   | --- | --- |
   | `completed`, exit 0 | next step, or `completed` after the last |
   | `completed`, exit ≠ 0 | `continueOnError` ? next : batch `failed` |
   | `failed` (`cannot_start`, refused) | batch `failed` |
   | `timed_out`, `cancelled` | batch `failed` / `cancelled` |
   | `lost`, or error code `interrupted` | batch `interrupted`; **never re-run**; later steps not started |

7. `UPDATE current_step`; loop.

**Recovery after a server restart:** `runners::tick` (`runners.rs:1390`, every 5 s) gets one more statement. It
selects `running` batches that have no driver in `AppState.runners.batch_drivers` (a `Mutex<HashSet>`) and spawns
`drive` for each. The driver then:
- continues waiting on a running step;
- resolves an already-finished step, then goes on;
- marks the batch `interrupted` (error `env_lost_on_restart`) when the batch used env and the next step is not yet
  started.

**Concurrency:** only one driver per batch, guarded by the in-memory set plus `SELECT … FOR UPDATE SKIP LOCKED` on
the batch row at each iteration. With several server replicas, the row lock makes a second driver skip.

### 4.3 Batch view (`GET`, also returned by `POST`/`cancel`)

```json
{
  "id": "bat_…", "workspaceId": "wsp_…", "status": "running|completed|failed|cancelled|interrupted",
  "currentStep": 2, "stepCount": 5, "error": null,
  "createdAt": "…", "finishedAt": null, "durationMs": null,
  "steps": [
    {"index": 0, "name": "deps", "status": "completed", "exitCode": 0, "durationMs": 812,
     "executionId": "job_…", "tail": "last ≤ tailLines lines, ≤ 2000 chars", "logBytes": 5310, "logTruncated": false},
    {"index": 1, "name": "build", "status": "running", "executionId": "job_…", "tail": "…"},
    {"index": 2, "name": "test", "status": "pending"}
  ],
  "truncated": false
}
```

- Steps not yet started show `pending`. Steps after a stop show `skipped`.
- `tail` comes from `fullrepo_execution_logs` (last 50 chunks, as `execution`), cut to `tailLines` and 2,000
  characters.
- The whole view is bounded to 24 KiB. Over that, tails are cut from the longest first, and `truncated:true`.
- Full output stays available per step through `get_execution_logs` and `read_execution_output`.

### 4.4 Cancel

Set `cancel_requested_at`, then send `JobCancel` for the running step (reuse the body of `cancel`,
`workspaces.rs:1366-1410`). Audit `batch.cancel`. Wait up to 6 s as today. Idempotent.

### 4.5 `start_execution` gains `waitSeconds`

`Start` (`workspaces.rs:~1000`) gets `wait_seconds: Option<i64>` (0–20). After the `201`/`200` path, if it is > 0,
reuse the wait loop of `execution` and return the same view, `logTail` included. The default 0 keeps today's
behaviour.

## 5. Security requirements (all mandatory)

1. **Per-step re-authorisation** (§4.2 step 3). A revoked token, a removed repository permission, an expired
   workspace, a device that withdrew `exec`, or a paused or revoked runner stops the batch before the next step.
2. **Task tokens:** `find` already scopes workspaces to `task_token_id` (`workspaces.rs:1254-1271`). The driver
   uses the same stored `token_id`.
3. **No re-run of uncertain steps** (§4.2 step 6). No automatic retry anywhere.
4. **Secrets:**
   - `steps[].command` is stored through `rules::redact_secrets`, as `start` does (`workspaces.rs:1187`);
   - env values are never persisted;
   - the batch view's `tail` is subject to the same exposure as `logTail` today. It is not new exposure, but it is
     documented in the tool description.
5. **Rate and size bounds:** 20 steps, 64 KiB of commands, one running batch per workspace, the 24 KiB view.
6. **Audit:** `batch.start`, `batch.cancel`, `batch.finish` (status, steps run), plus the existing
   `execution.start` per step with `batchId` in details.
7. **MCP audit duration:** add `durationMs` to `details` in `mcp::call` (`mcp.rs:386-424`). Measure with `Instant`
   around the `timeout` future. This is for O12 measurement and has no behaviour change.

## 6. Refactor needed (no behaviour change)

Extract from `start` (`workspaces.rs:1062-1251`):

```rust
pub(super) struct StartSpec { command, working_directory, env, timeout, network, output_bytes, pty,
                              idempotency_key, batch: Option<(String, i32)> }
pub(super) enum Started { New(Execution), Existing(Execution) }
pub(super) async fn start_inner(state: &AppState, user: &User, repo: &Repository, workspace: &Workspace,
                                spec: StartSpec, count_rate: bool) -> Result<Started>
```

- `start` = input validation + `usable` + `start_inner(…, count_rate: true)` + optional wait.
- The driver calls `start_inner(…, count_rate: false)`.
- The `execution_running` conflict must now also be raised while a batch is `running`. Add
  `AND NOT EXISTS (SELECT FROM fullrepo_execution_batches WHERE workspace_id=$1 AND status='running' AND id IS DISTINCT FROM $batch)`
  to the readiness check, so a single `start_execution` cannot slip between two steps of a batch.

The existing tests in `tests/workspaces.rs` and `tests/native.rs` must pass unchanged before any batch code is added
(commit 1 = refactor only).

## 7. MCP changes (`src/mcp/tools/workspace.rs`, `src/mcp/tools.rs`)

New tools (registry grows 72 → 74), listed only when runners are enabled, like the other workspace tools:

| Tool | Kind | REST | Annotations |
| --- | --- | --- | --- |
| `run_batch` | `write(…, Access::Push, "/batches", body)` | POST workspace `/batches` | `readOnlyHint:false`, `destructiveHint:false` |
| `get_batch` | `read` | GET `/batches/{batchId}?waitSeconds` | `readOnlyHint:true` |

`cancel_execution` gets an alternative argument, `batchId`.
- Its schema becomes `oneOf: [{required:[executionId]}, {required:[batchId]}]`, with `required: ["repo"]`.
- The shape routes to `/batches/{id}/cancel` when `batchId` is given.
- This avoids a third tool.

`start_execution` gets `waitSeconds` (0–20).

Descriptions are self-contained in the first 512 characters (OpenAI guidance):

- **`run_batch`:** "Run up to 20 shell commands one after another in a workspace with one call: a whole phase (inspect, build,
  test, clean up). Each step is a normal execution with its own exit code, duration and last lines; a failing step
  stops the rest unless continueOnError. Prefer project scripts (make, npm, cargo, docker compose). waitSeconds
  answers in the same call when it ends within it; otherwise follow with get_batch. A lost or interrupted step is
  never re-run."
- **`get_batch`:** "Status and per-step results of a batch; waitSeconds (≤ 20) waits for the end. Full output of a step:
  get_execution_logs with its executionId."
- **Workspace `INSTRUCTIONS`** (`workspace.rs:8-33`) gain one line: "Several commands: run_batch, not one
  start_execution each."

**Validator (`Tool::accepts`, `tools.rs:826-954`):** `steps` is an array of objects whose properties include a
boolean (`continueOnError`). Today item properties other than string and integer are refused (`tools.rs:900`).
- Extend that inner match with `Some("boolean") => value.is_boolean()`.
- Add the integer `maximum` check for items, which is missing today, so that `tailLines ≤ 200` is enforced.
- `env` reuses the existing string-map branch.
- Add unit tests for the new branches in `tools.rs` tests.

**Shapes:** both tools use `Shape::Json`. `run_batch` takes `rest.path_arg = workspaceId`, suffix `/batches`.
`get_batch` takes `rest.path = "/batches/"` with path argument `batchId` and query `["waitSeconds"]`.

**Timeouts:** `waitSeconds` ≤ 20 stays below the 30 s MCP timeout, which is unchanged.

## 8. CLI, agent, web

- **CLI/agent:** none. Steps arrive as ordinary `exec.run` jobs.
- **Web:** none in O1. The executions list already shows each step. A batch grouping is a follow-up.
- **Docs:** update `docs/RUNNERS.md` (batches), `docs/NATIVE-AGENT.md` (one line), `docs/MCP.md` (tool list), and
  `docs/AI-CODING-MCP-COMPATIBILITY.md` (confirmation count: one per batch).

## 9. Acceptance tests (focused; extend existing harnesses, no new suites)

In `cli/crates/fullrepo-server/tests/workspaces.rs`, which has a sandbox fake runner:

1. A 3-step batch where all pass: one `run_batch` with `waitSeconds:20` returns `completed`. There are 3 execution
   rows with `batch_id`, exit codes and durations, and the batch view is ≤ 24 KiB.
2. Step 2 exits 1: the batch is `failed`, step 3 `skipped`. With `continueOnError` on step 2, all 3 run.
3. An idempotent repeat of `run_batch` returns the same batch id. No new executions.
4. While a batch runs, `start_execution` → `409 execution_running`, and a second `run_batch` → `409`.
5. Cancel during step 2: the batch is `cancelled`, the step `cancelled`, step 3 `skipped`.
6. The runner disconnects during step 2 (lease expiry → `lost`): the batch is `interrupted`, step 3 is never started,
   and the runner never receives step 2 again.
7. Token revoked between steps: the batch is `failed` with `step_not_allowed`, and the next step is not started.
8. Server restart simulation: stop the driver (drop the task), call `runners::tick`. The driver resumes and no step
   is started twice (assert by the step idempotency key).
9. Env batch across a restart: `interrupted` with `env_lost_on_restart`.
10. Rate: one batch of 20 steps consumes 1 rate unit. The 31st `start_execution` in a minute is still refused.
11. Secrets: a command containing an `fr_…` token is redacted in the stored batch and execution rows. Env values
    never appear in any row.

In `tests/native.rs`, using a real `fr agent` against the test server:

12. A native batch `pwd; false; echo after` with `continueOnError` on step 2: exit codes 0/1/0, and the working
    directory is respected.

In `tests/mcp.rs`:

13. `tools/list` contains `run_batch` and `get_batch` with correct annotations. `cancel_execution` accepts `batchId`.
    `start_execution` with `waitSeconds:5` on a fast command returns the final status in one call.
14. The MCP audit row has `durationMs`.

**Benchmark** (O12-lite #1, local): rerun [o0-evidence/bench.py](o0-evidence/bench.py) with a `run_batch` variant of
the "ten commands" case.

| Case | Expected |
| --- | --- |
| 10 commands with `run_batch` | 1 call (≤ 2 if it ends after `waitSeconds`) and 1 write |
| No-op `start_execution` with `waitSeconds` | 1 call |

## 10. Delivery sequence (separate commits on `feat/o1-batch`)

1. Refactor `start` → `start_inner`. Existing tests green.
2. Schema plus the `batch.rs` REST handlers and driver, with tests 1–11.
3. `start_execution` `waitSeconds`, and `durationMs` in the MCP audit.
4. MCP tools, validator extension, instructions, with tests 13–14.
5. Native test 12, docs, benchmark rerun → `docs/optimization/O1-REPORT.md`.

**Estimated size:** about 700–900 lines of Rust (half of it tests); no new dependencies.

**Rollback:** the feature is additive behind `runners.enabled`. Leaving the tables in place is harmless. Reverting
the server binary removes the tools.

## 11. Open questions for approval

1. Rate accounting: is one unit per batch acceptable, or should each step count? This plan proposes one unit; the
   bounds are in §5.5.
2. Should `run_batch` be allowed for **task tokens**? This plan proposes yes: steps run in a workspace the task
   token created, and commits still go through `commit_workspace` checks.
3. Should the web UI group batch steps in O1, or in a follow-up? This plan proposes a follow-up.
