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

Authority-over-time follow-up (`--test workspaces o1_`: 13 passed, 0 failed; `--lib` 109 passed):

| Test | Proves |
| --- | --- |
| `o1_bearer_expiry_stops_the_batch_between_steps_and_no_credential_is_stored` | real JWT `exp` kept; expiry between steps ends `authorization_expired`; the running step finishes; no JWT/PAT in views, batch/execution rows, audit |
| `o1_web_session_expiry_and_revocation_stop_the_batch_between_steps` | valid session completes; row removed = `authorization_revoked`; expired = `authorization_expired` (session rows created in SQL) |
| `o1_absolute_lifetime_blocks_new_steps_but_lets_the_running_step_finish` | 1 s lifetime: step 1 completes, step 2 skipped, `batch_expired` |
| `o1_an_expired_batch_never_resumes_after_a_restart` | rows with a past deadline and a legacy row without one (25 h old) end `batch_expired`; nothing runs |
| `o1_a_cancellation_during_the_step_transition_wins_over_the_next_step` | cancellation committed while the driver waits on the row lock: step 2 never starts |
| existing `o1_revoked_tokens...`, `o1_cancellation...`, `o1_lost_steps...`, `o1_credentials...` | PAT/task-token revocation, scope, cancel, restart, redaction unchanged |

Not covered: a real cookie login for the session case (the session id extraction in `authenticate_session` is one
line, reviewed not tested), and log output scanning.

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
- **Resolved: authority over time (follow-up).** Earlier a Keycloak JWT or web-session caller was only re-checked
  for account status between steps, and a batch could live for 20 x 24 h. Now:
  - **Absolute lifetime.** `deadline_at` is stored at creation (`fullrepo.runners.batch-max-lifetime-seconds`, env
    `FULLREPO_RUNNERS_BATCH_MAX_LIFETIME_SECONDS`, default 86 400 = 24 h; tests use 1 s). It is checked before every
    step, under the batch's row lock, also after a restart. Rows created before the column existed use
    `created_at + 24 h`. An expired batch never resumes.
  - **Keycloak bearer.** Only the token's `exp` is kept (`auth_expires_at`); the token is never stored, refreshed or
    logged. No new step starts after it.
  - **Web session.** Only the session row id (`session_id`, an identity column, not the cookie or its hash) is kept.
    Before each step the row is looked up: gone (logout, revoked, drained by the supervisor) or `expires_at` passed.
    Nothing is refreshed.
  - **PAT and task tokens** are unchanged: `reload_user` (revocation, expiry, lineage, scope, ownership) plus
    `usable`/`check_workspace`.
  - **Terminal reasons.** Status `failed` (the status set is unchanged, so an older server can still read the row),
    `error` starts with the code, and the view has `endReason`: `batch_expired`, `authorization_expired`,
    `authorization_revoked` (also for a disabled account or a revoked PAT/task token; besides the existing `step_not_allowed`, `execution_rate_limited`, `runner_offline`).
  - **Running step at expiry.** A step already dispatched runs to its end or its own timeout, as a single execution
    does when its token expires; only new steps are blocked. The worst case is one step beyond the deadline.
  - **Order before dispatch.** The batch row is locked first (`FOR UPDATE`); cancel flag, current step, deadline,
    credential, account/token, permissions and workspace are all judged under that lock, immediately before the step
    is recorded. A cancellation waits for the lock and is seen; one that arrives after the step was recorded but
    before its job was assigned is sent again once the runner knows the job.
  - **Restart.** A step recorded but unreported stays uncertain: it is never started again (the unique
    `(batch_id, batch_step)` index; lost/interrupted ends the batch). Completed steps stay completed.
  - No raw tokens, cookies, refresh tokens or env credentials are written to batch rows, views or audit (tested).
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
- **Rollback:** an older server ignores the new table and columns (the follow-up adds three nullable columns
  `deadline_at`, `auth_expires_at`, `session_id`; the old binary names its columns explicitly in every INSERT and
  SELECT and the `status` CHECK is unchanged, so it reads and writes these rows; it does not enforce them).
  - Running batches then have no driver: their current step finishes normally, later steps never start, and the
    batch row stays `running` until a newer server resumes or ends it.
  - Deleting the table is not needed.
- **Deployment:** server only. No agent, CLI or web release. No new configuration.

### Rollback and deployment drain

Before rolling back to a server without O1 (or to one without the follow-up), drain the batches:
1. List running batches: `SELECT id,workspace_id,user_id,created_at,deadline_at FROM fullrepo_execution_batches WHERE status='running';`
2. Cancel them (`cancel_execution` with `batchId`) or wait until they end; a batch is bounded by its step
   timeouts and by the 24 h deadline.
3. Only then switch binaries. The old binary has no driver, so a batch left `running` keeps its current step to the
   end, never starts the next, and stays `running` (it blocks new batches/executions in that workspace) until a
   newer server resumes it (an expired one then ends `batch_expired`) or the row is ended by hand.
No data migration is needed in either direction.

## 9. Remaining limitations

- Sequential only (parallelism is O4/O5). No `pty` or per-step `network: registries` in batches.
- After a server restart, batches that used `env`, or a command that held a credential, end `interrupted` before
  their next step.
- Step tails are ≤ 2,000 characters each and the view is ≤ 24 KiB; full output is through the existing log tools.
- A step running when the deadline or the credential ends is not interrupted (§6); it can overrun by its own timeout.
- Not verified here: real sandbox containers, browser tests (skipped locally), MCP `2026-07-28`, and a real ChatGPT
  session (O12-lite).

## 10. Recommendation

O1 is **ready for independent acceptance** on a non-production server:
1. Run the sandbox container tests on a host with the S3 images.
2. Run one real ChatGPT session of the 16-step workflow (O12-lite #1), counting calls and confirmations from the new
   `durationMs` audit rows.
3. Decide on the batch lifetime cap (§6) before production.

## Independent local acceptance

2026-12-14, this Mac only: server built from `09b5d38` (`597ca1d` adds tests only), released agent **`fr 0.3.0`** (the
installed binary), fake identity provider, throwaway database `fullrepo_o1_acc_*` (dropped), PAT created through
`/api/auth/tokens`, all calls over MCP. Script `deploy/o1-acceptance/run.sh`, trimmed log
`docs/optimization/o1-evidence/acceptance-2026-12-14.txt`.

| # | Check | Result | Observed |
|---|---|---|---|
| 1 | Ten sequential steps, one batch | PASS | `completed`, 10 steps exit 0, side-effect file in order 1..10 |
| 2 | `waitSeconds` bounded | PASS | fast: `completed` inline with `logTail`; `sleep 8` with wait 2: `running` after 2 s, later `completed` |
| 3 | Step history and full output | PASS | `get_execution` shows `batchId`/`batchStep`/duration; `get_execution_logs` returned all 300 lines |
| 4 | Cancel running batch | PASS | `cancel_execution{batchId}`: step 1 `cancelled`, steps 2-5 `skipped`, only step 1 started |
| 5 | Stop-on-error / `continueOnError` | PASS | default: `failed`, exit 3, next `skipped`; with flag: `completed`, next step ran |
| 6 | Idempotent replay | PASS | same batch id, 3 steps ran 3 times, 3 execution rows |
| 7 | Server `kill -9` mid-step, restart | PASS | batch resumed and `completed`; every step ran exactly once; no duplicate `(batch, step)` rows |
| 8 | Agent stop/start mid-step | PASS | step `interrupted`, batch `interrupted`, later steps `skipped`, never re-run (as documented) |
| 9 | Rate limit (6/min, 9 steps) | PASS | 6 steps ran at once, 3 held back, run after the window slid; batch `completed`; steps count against the limit |
| 10a | PAT revoked mid-batch | PASS | `DELETE` token 204; running step finished, next `skipped`, batch `failed` (`step_not_allowed: ... token was revoked`) |
| 10b | Lifetime 5 s | PASS | `failed`, `endReason=batch_expired`, step 2 not started; running step 1 completed |
| - | Bearer `exp`, web session | Not rerun | covered by integration tests |
| - | Sandbox batch | Outstanding | no local FullRepo sandbox images; none built |

Notes: the acceptance run showed a revoked PAT ending with `endReason=step_not_allowed`. It was changed afterwards so
that a disabled account or a revoked, expired or orphaned PAT/task token ends with `authorization_revoked`, like the
Bearer/web-session cases (covered by `o1_` tests; the acceptance run was not repeated for this one-line change). No server defects found; the first script
runs failed only on script errors (a missing `idempotencyKey`, which the schema requires).

## Final security review (credential exposure, cancellation race)

- **Platform logs:** the 53 `tracing` sites were reviewed. None logs a bearer token, PAT, task token, session cookie,
  refresh/id token or environment value. Token-related sites (`web_auth.rs`, `oidc.rs`) log the IdP's error text or a
  JWT decode error only. A residual risk: an IdP that echoes a secret in `error_description` would be logged.
- **Errors to callers:** internal errors return a fixed "Internal server error". Batch and step errors pass through
  `redact_secrets`.
- **Batch summaries, audit, DB rows:** only environment variable *names* are stored, audited or returned; values live
  in memory for the batch and are cleared when it ends. A batch row holds `auth_method`, `token_id`,
  `auth_expires_at` and `session_id`, never a secret.
- **Command output is user data.** stdout/stderr of a command are stored as produced. `redact_secrets` is
  pattern-based, so a command that prints a secret (e.g. `echo $SECRET`) can still place it in the execution log. This
  is not claimed to be redactable.
- **Cancellation race:** `o1_cancel_between_step_record_and_dispatch_is_not_lost` holds the step's job at the fake
  runner (assigned, not accepted), cancels, then releases. It asserts the batch ends `cancelled`, the runner received
  `JobCancel` for that job, later steps never reached the runner, and exactly one execution row exists. Passed 5/5.
  Limitation: the hold is after dispatch, not between the DB commit and the send inside `start_step` (that would need
  a production seam); a cancel landing before the runner knows the job is covered by the post-dispatch cancel re-send.
- The log review was static (code review), not a dynamic capture of log output.

## Deployment (2026-12-14, 0.6.0)

| Item | Result |
| --- | --- |
| Merge | `feat/o1-batch` into `main` without fast-forward: `862f918` (version commit `c98ae91`), pushed. Untracked `.fullrepo/` and `.fullrepoignore` files untouched |
| Final changes before merge | `709f584` revoked PAT/task token or disabled account ends a batch with `authorization_revoked`; `6311511` identity-provider errors are logged as the OAuth `error` code plus an `error_description` with secret patterns and words of 32+ characters redacted, control characters removed, cut to 200 characters (unit test `idp_errors_are_reduced_to_a_code_and_a_redacted_description`; lib tests 110 passed) |
| Component | **server** only: `fullrepo:862f918` = `589aae685cc3` (0.6.0). Web (`fullrepo-web`, 0.5.1), CLI, native agent and VS Code extension not rebuilt or republished |
| Drain | Before the switch: 0 running executions (`timed_out` 2, `completed` 34, `cancelled` 1); no batch table existed yet, so no active batches |
| Backup | `/srv/fullrepo/backups/fullrepo-20261213T215644Z-pre-862f918/`: `database.dump` (84.9 MB, 53 table-data sections), `blobs.tar.gz` (480.5 MB), `compose.yaml`, `.env` (0600), `containers-pre-862f918.txt`; `SHA256SUMS` verified |
| Switch | `fullrepo:prev` = `b4ec8e1b3663` (`0afe204`, 0.5.0); `docker compose up -d --no-deps --no-build --force-recreate server`. No other container changed (name/image list identical before and after) |
| Downtime | `/healthz` probed every 0.1 s: 19 failed probes over **7.8 s** |
| Migration | Idempotent schema at start: `fullrepo_execution_batches` (with `deadline_at`, `auth_expires_at`, `session_id`), `fullrepo_executions.batch_id/batch_step`, indexes `execution_batches_{idempotency,finished,running}_idx`, `executions_batch_step_idx`. No error lines |
| Data | Row counts of all 53 tables before/after: identical except `fullrepo_audit_events` +1 (`runner.connect` of the MacBook agent) and the new empty `fullrepo_execution_batches`. Repositories 11, commits 156, releases 2, user tokens 6, devices 1, checkpoints 4, executions 37 |
| After | `/api/version` 0.6.0 `862f918`, runner protocol 1; `/healthz` 200; `/` 200; `/install.sh` 200; `/.well-known/oauth-protected-resource/mcp` 200; anonymous `/api/auth/self` and `POST /mcp` 401; runner WebSocket 101; container healthy, 0 restarts, 0 error lines |
| Agent | The MacBook `fr 0.3.0` reconnected by itself (runner protocol 1); no agent release needed |
| MCP | Tool set as in §MCP (`run_batch`, `get_batch`, `start_execution.waitSeconds`, `cancel_execution` with `batchId`). An authenticated production `tools/list`/`run_batch` was **not** run here (needs your credential); it is the first step of the ChatGPT acceptance |
| Sandbox | Not run: no FullRepo sandbox images exist locally or on the host; none built. Outstanding |

### Rollback

1. `ssh lifehub 'docker tag fullrepo:prev fullrepo:latest && cd /srv/fullrepo && docker compose up -d --no-deps --no-build --force-recreate server'` (back to `0afe204`, 0.5.0).
2. Before rolling back with batches running: list them (`SELECT id,status FROM fullrepo_execution_batches WHERE status='running'`) and cancel them (`cancel_execution` with `batchId`) or wait for them to end. 0.5.0 ignores the batch table and columns; a batch left `running` is not continued by 0.5.0; if 0.6.0+ is started again it resumes the batch within its 24 h deadline, each step at most once (or ends it `interrupted` when it needs env values held only in memory), so cancel before rolling back.
3. No database restore is needed (additive schema only). Data backup: `backups/fullrepo-20261213T215644Z-pre-862f918/`.

### ChatGPT acceptance

Prepared, not run: [O1-CHATGPT-ACCEPTANCE.md](O1-CHATGPT-ACCEPTANCE.md) and the disposable project with setup and teardown in
[deploy/o1-acceptance/chatgpt-project/](../../deploy/o1-acceptance/chatgpt-project/SETUP.md). Approval counts and client
latency must be measured in the real ChatGPT conversation.
