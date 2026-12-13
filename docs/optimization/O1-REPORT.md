# O1 — Batch execution and fast command results: report

Date: 2026-12-14. Branch `feat/o1-batch` (from `main` at `d23513e`). Not merged, pushed or deployed. Plan:
[O1-IMPLEMENTATION-PLAN.md](O1-IMPLEMENTATION-PLAN.md), with the approved decisions applied (§7). Evidence:
[o1-evidence/](o1-evidence/).

## 1. Result

- `run_batch` runs up to 20 commands one after another in a sandbox or native workspace with **one MCP call and one
  write confirmation**. Each step is an ordinary execution, with its own id, exit code, duration and bounded tail.
- `start_execution` with `waitSeconds` (0–20) answers a short command in **one call**. When the wait expires, it
  returns the id and `running`; the command keeps running.
- On the local stack, ten short native commands need **20 calls → 1 call**, **10 writes → 1 write**, and
  **23.7 KB → 6.3 KB** of responses. All variants got about 40 % faster (3.7 s → 2.1 s), because waiting calls are now
  woken when an execution ends instead of at their next poll.
- No runner or agent change. The installed agent 0.3.0 ran every batch.

## 2. Architecture

```
run_batch ─► batch::start ─┬─ StartSpec::check per step (= start_execution's checks)
                           ├─ usable(Push) + check_workspace per step (= start_execution)
                           ├─ tx: lock owner · insert batch · admit(step 0)   ── refused ⇒ no batch
                           └─ dispatch(step 0) · spawn driver
driver (tokio task, one per batch per process; resumed by runners::tick)
   loop: step running? ─ wait (woken by runners::finish, else 250 ms / 1 s poll)
         step ended?   ─ decide: next | completed | failed | cancelled | interrupted
         not started?  ─ reload_user · usable · check_workspace · tx(batch row FOR UPDATE) · admit · dispatch
```

- The **single execution engine is unchanged**. `start` was split into `StartSpec::check` (input), `check_workspace`
  (backend, device capability, network), `admit` (transaction: owner lock, workspace ready, rate, idempotency,
  batch exclusivity, insert) and `dispatch` (audit, signed assignment).
- `start_execution` and batch steps use the same functions.
- **Durable progress:**
  - `fullrepo_execution_batches` stores status, `current_step`, stored steps, env names and the caller identity
    (user, token, auth method).
  - Executions gain `batch_id` and `batch_step`, with a unique index, so a step is started at most once.
- **Wake-up:** `runners::finish` calls `Notify::notify_waiters()`. `get_execution`/`start_execution` `waitSeconds`,
  `get_batch`, `run_batch` `waitSeconds` and the driver wait on it, with polling kept as the fallback.

## 3. Changed files

| File | Change |
| --- | --- |
| `cli/crates/fullrepo-server/src/runners/workspaces.rs` | `start` split into `StartSpec`/`admit`/`dispatch`; `waitSeconds` on start; shared `wait_for`/`with_tail`/`until_ended`; batch routes; `batchId`/`batchStep` in execution views |
| `cli/crates/fullrepo-server/src/runners/workspaces/batch.rs` (new) | REST `start`/`read`/`cancel`, view (bounded 24 KiB), driver, restart resume |
| `cli/crates/fullrepo-server/src/runners/schema.sql` | `fullrepo_execution_batches`, indexes, `batch_id`/`batch_step` columns (additive) |
| `cli/crates/fullrepo-server/src/runners.rs` | Hub: batch memory, driver set, `finished` notify; `tick` resumes batches; retention deletes old batches |
| `cli/crates/fullrepo-server/src/auth.rs` | `reload_user`: the caller as now (account active; token not revoked, expired or orphaned) |
| `cli/crates/fullrepo-server/src/mcp/tools/workspace.rs` | `run_batch`, `get_batch`; `start_execution.waitSeconds`; `cancel_execution.batchId`; instructions |
| `cli/crates/fullrepo-server/src/mcp/tools.rs` | `cancel_execution` → batch cancel route; validator accepts boolean and bounded integer item fields |
| `cli/crates/fullrepo-server/src/mcp.rs` | Audit details gain `durationMs`, `batchId`, `steps` (count only) |
| `cli/crates/fullrepo-server/tests/workspaces.rs` | Scripted fake runner + 8 O1 tests; tool count 72 → 74 |
| `cli/crates/fullrepo-server/tests/native.rs` | Native batch test with an agent crash during a step |
| `cli/crates/fullrepo-server/tests/mcp.rs` | Audit test accepts `durationMs` |
| `docs/MCP.md`, `docs/RUNNERS.md`, `docs/NATIVE-AGENT.md` | Tool rows, batch rules, one line for devices |

## 4. Tests (focused; run locally against PostgreSQL on 127.0.0.1:55432)

| Suite | Result |
| --- | --- |
| `fullrepo-server --lib` | 109 passed, 1 ignored (needs `REPLAY_REPO`) |
| `--test workspaces` | 24 passed (16 existing + 8 O1), 11 ignored (need a container engine or the acceptance hosts) |
| `--test native` (real agent code, real commands) | all passed, including the O1 test. The two browser tests skip themselves here (no Playwright Chromium in the test environment) |
| `--test mcp`, `--test mcp_authoring`, `--test handoff`, `--test tasks`, `--test task_tokens` | 7, 6, all, 5, 8 passed |
| `cargo clippy -p fullrepo-server --tests` | no warnings |
| O1 tests repeated | 3 consecutive green runs |

Acceptance scenarios mapped to tests:

| Scenario | Test |
| --- | --- |
| Ten short commands in order through one batch; independent execution records | `o1_ten_short_commands_run_in_order_through_one_batch` |
| Short command in one call; long command returns its id, keeps running; old behaviour without `waitSeconds` | `o1_short_commands_answer_in_one_call_and_long_ones_return_their_id` |
| Stop-on-error and `continueOnError`; idempotent repeat starts nothing; > 20 steps refused | `o1_failed_steps_follow_stop_on_error_and_repeats_are_idempotent` |
| Cancellation prevents remaining steps; nothing slips in between steps | `o1_cancellation_stops_the_batch_and_nothing_slips_in_between` |
| Lost step never repeated; restart resumes without repeating finished steps; memory-only values lost ⇒ `interrupted` | `o1_lost_steps_are_never_repeated_and_restarts_resume_without_duplicates` |
| Revocation between steps stops the batch; task tokens cannot see, cancel or start in another's workspace | `o1_revoked_tokens_stop_the_batch_and_task_tokens_keep_their_scope` |
| Limits cannot be bypassed: each step counts; a refused first step creates no batch | `o1_batches_count_every_step_against_the_execution_rate` |
| Credentials and env values not stored (batch, executions, audit) | `o1_credentials_and_environment_values_are_not_stored` |
| Native: order, `workingDirectory`, env, `continueOnError`; agent crash mid-step ⇒ each step ran exactly once | `o1_native_batches_run_on_the_device_and_survive_an_agent_restart` |
| Existing single-command behaviour | all pre-existing workspace, native, handoff and task tests unchanged and green |

**Sandbox coverage:**
- sandbox batches were tested through the protocol-level fake runner (the server path is identical);
- real containers were **not** run, because there is no container engine with the S3 images on this machine;
- native batches ran with the real agent code.

## 5. Benchmark (local, controlled)

**Stack:**
- the debug `fullrepo-server` built from this branch;
- a private PostgreSQL 16 container;
- the fixture issuer;
- the installed `fr agent` 0.3.0 as a native device sharing a scratch directory, on the same MacBook.

All of it was removed afterwards. The rate limits of this throwaway server were raised (MCP 10,000/min, executions
1,000/min) so that throttling did not distort timings.

**Workload:** ten one-line commands `echo <tag>-N >> order.txt`. Correctness means the file holds exactly the ten
lines in order. Each variant was run 5 times; the table shows medians.
[bench_o1.py](o1-evidence/bench_o1.py).

| Variant | MCP calls | Write calls (confirmations) | Wall time | Request / response bytes | Agent execution | FullRepo + transport overhead | Correct |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A — start + get_execution per command | 20 | 10 | **2,112 ms** (3,681 before wake-up) | 4,552 / 23,735 | 713 ms | 1,399 ms | 5/5 |
| B — start_execution `waitSeconds` | **10** | 10 | 2,097 ms (3,493) | 2,842 / 12,863 | 729 ms | 1,368 ms | 5/5 |
| C — one `run_batch` | **1** | **1** | 2,143 ms (3,148) | 644 / 6,272 | 718 ms | 1,425 ms | 5/5 |

Notes:
- **Before/after on `main`:** O0 measured A on `main` as 20 calls and 3,655 ms
  ([O0 baseline](O0-EFFICIENCY-BASELINE.md) §3). The O1 build before the wake-up fix gave 3,681 ms, so the refactor did
  not regress the single-command path. The figures in brackets are that pre-wake-up build
  ([result-poll.json](o1-evidence/result-poll.json)).
- **Per-step cost:** about 210 ms per step in every variant. About 72 ms of that is the agent running the command;
  the rest is dispatch, the agent's supervisor start and recording. Locally a batch is not faster than individual
  calls, and it was not expected to be: the gain is in calls and confirmations.
- **Projection for ChatGPT (*estimate*, not measured):** O0 measured about 9 s of client reasoning and transport per
  tool call. For ten commands that is about 180 s of turns for A, 90 s for B and 9 s for C, plus up to 10, 10 and 1
  write confirmations. ChatGPT's own approval and reasoning latency cannot be measured from FullRepo; O12-lite must
  measure it in a real chat.

## 6. Security and compatibility findings

**Security:**
- **No broader rights than single calls.** Every step goes through `usable(Push)`, `check_workspace` and `admit`,
  the code `start_execution` uses, after `reload_user`. Workspace ownership and task-token scoping come from the same
  `find`.
- **Limits.**
  - Every step counts against the execution rate.
  - A held-back step waits at most 60 s, then the batch fails.
  - Batch size ≤ 20, commands ≤ 64 KiB in total, one running batch per workspace.
  - MCP still counts one call per `run_batch` (the decision).
- **No repetition.**
  - The unique `(batch_id, batch_step)` index means a step starts once.
  - A `lost`/`interrupted` step ends the batch.
  - Retried admissions happen only when nothing was inserted (rate or runner offline).
- **Secrets.**
  - Stored commands are redacted.
  - Env values and commands as given exist only in memory, and are dropped when the batch ends.
  - Audit records the step count only.
- **Finding: callers that cannot be re-validated.** For a Keycloak JWT or web-session caller, the server can only
  re-check the account before later steps, not the token's expiry. The supervisor's `withdraw` has the same limit
  today.
  - A batch's lifetime is bounded only by its steps' timeouts (native: up to 20 × 24 h).
  - Recommendation (small follow-up): cap the total batch lifetime, e.g. 24 h, or store the JWT expiry and refuse new
    steps after it.
- **Approval semantics.** One confirmation now covers up to 20 commands. The full command list is in the tool
  arguments, so clients that show arguments show all of them. This reduces confirmations, as requested; it does not
  bypass a client's policy, and every command is still subject to FullRepo's server-side checks.

**Compatibility:**
- Additive only:
  - 2 new tools (catalogue 72 → 74);
  - optional `waitSeconds`;
  - `cancel_execution` accepts `executionId` or `batchId` (its schema moved `executionId` from `required` into
    `oneOf`, and existing calls are unchanged);
  - new keys `batchId`/`batchStep` in execution views;
  - `durationMs` in audit details.
- `get_execution` long-polling now answers as soon as the end is recorded. That is the same contract, with less delay.
- Runner protocol unchanged. Agents 0.3.x are compatible (benchmark). Web UI untouched; steps appear in the existing
  execution history.

## 7. Decisions applied and deviations from the plan

| Topic | Plan | Implemented |
| --- | --- | --- |
| Rate | One unit per batch (proposed) | **Each step counts** (decision). Behaviour at the quota: the step waits up to 60 s; then `failed` with `execution_rate_limited`; a refused first step creates no batch |
| Task tokens | Allowed | Allowed; scope preserved (tested) |
| Web UI | Defer | Not touched |
| Runner offline between steps | Not specified | Waits up to 60 s like the rate; then `failed` with `runner_offline` (it is certain the step did not start) |
| Wake-up on end | Not planned | Added (`Notify`), because the benchmark showed polling dominated batch latency |
| Commits | Refactor as a separate first commit | The refactor and the batch server code share one commit, since `admit` needs the batch table; MCP + tests and the wake-up are separate commits |

## 8. Migration

- **Schema:** additive DDL in `runners/schema.sql`, applied automatically at startup by `runners::prepare` (only when
  `runners.enabled`). Idempotent. No data migration.
- **Rollback:** an older server ignores the new table and columns.
  - Running batches then have no driver: their current step finishes normally, later steps never start, and the
    batch row stays `running` until a newer server resumes or ends it.
  - Deleting the table is not needed.
- **Deployment:** server only. No agent, CLI or web release. No new configuration.

## 9. Remaining limitations

- Sequential only (parallelism is O4/O5). No `pty` or per-step `network: registries` in batches.
- After a server restart, batches that used `env`, or a command that held a credential, end `interrupted` before
  their next step.
- Step tails are ≤ 2,000 characters each and the view is ≤ 24 KiB; full output is through the existing log tools.
- The JWT/session re-validation limit (§6).
- Not verified here: real sandbox containers, browser tests (skipped locally), MCP `2026-07-28`, and a real ChatGPT
  session (O12-lite).

## 10. Recommendation

O1 is **ready for independent acceptance** on a non-production server:
1. Run the sandbox container tests on a host with the S3 images.
2. Run one real ChatGPT session of the 16-step workflow (O12-lite #1), counting calls and confirmations from the new
   `durationMs` audit rows.
3. Decide on the batch lifetime cap (§6) before production.
