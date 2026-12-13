# AI Coding: S5 report, development checkpoints and cross-client handoff

Date: 2026-12-13. Branch `feat/s5-handoff` from `main` at `6002379`, merged as `bdb65bc` and **deployed as 0.4.0**
([record](#deployment-2026-12-13)). Cross-client acceptance prepared, not yet run. S6 not started. Progress notes for a resuming session: [AI-CODING-S5-PROGRESS.md](AI-CODING-S5-PROGRESS.md).

A user can move a development task between ChatGPT, Claude Code, Codex, Gemini or any other MCP client without pasting
the old conversation. The client that stops saves a checkpoint; the next one reads it and gets, computed at that moment,
what changed since: commits on the branch, uncommitted workspace changes (by hash), and the real status of the commands
that were running. FullRepo assigns no work and orchestrates nothing; the user chooses the client.

## Status

| Part | State |
| --- | --- |
| Versioned, owner-private checkpoints per (repository, user, taskRef) | Implemented, tested |
| Server-verified state vs AI-written summary | Implemented, tested (`verified` and `summary` are separate objects) |
| Live freshness on read (branch, default branch, workspace, executions, newer versions) | Implemented, tested |
| Concurrency: version conflict, workspace-changed refusal, work started after the checkpoint | Implemented, tested |
| Running, interrupted and lost executions reported, never repeated | Implemented, tested with the real agent |
| Recovery after the session ended (compare with a new session), history paging | Implemented, tested |
| Cross-user and task-token isolation | Implemented, tested (404) |
| Secrets, size and field bounds of the summary | Implemented, tested |
| Works with runners off (branch-only handoff) | Implemented, tested |
| MCP: `save_checkpoint`, `get_checkpoint`, `list_checkpoints` (45 tools, 72 with runners) | Implemented, tested |
| Real cross-client acceptance | **Prepared, not run**: [CROSS-CLIENT-ACCEPTANCE.md](../deploy/s5-acceptance/CROSS-CLIENT-ACCEPTANCE.md), environment ready on the Mac |
| Deployment | **Done**: `bdb65bc`, 0.4.0, 10.1 s downtime ([record](#deployment-2026-12-13)) |

## How clients should use it: checkpoint after every milestone

A checkpoint is only as useful as it is recent. A client can stop without warning (a usage limit, a closed tab, a lost
connection), so the MCP instructions and the `save_checkpoint` description tell clients to save after every meaningful
milestone (files written, tests run, a long command started), not once at the end. Each save is cheap (one row, hashes
and references), and the chain of versions is the task's history. The server never saves on a client's behalf and
never assigns work: no orchestration, no editing lock, no AI memory.

## Existing infrastructure reviewed and reused

| Existing | Used for |
| --- | --- |
| External `taskRef` of task tokens (`fullrepo_user_tokens.task_ref`, branch `ai/<taskRef>`, `get_task`), no task object ([AI-NATIVE-PLAN](AI-NATIVE-PLAN.md) decisions 7, 8) | Task identity of a checkpoint chain; a task token is bound to its own task; `get_task` shows the caller's latest checkpoint |
| Branch heads and the commit graph (`commits::Graph`) | Branch head at save; `same` / `advanced` / `created` / `diverged` / `deleted` and the commits since on read |
| Workspace changes against the base commit (S3 `fs.manifest` / `fs.hash` through `source::compute`) | Changed files with SHA-256 hashes at save, a `changesHash`, and the comparison on read. No new runner job, no agent change |
| Execution rows kept current by the runner gateway (S0 lease → `lost`, S3.1 `interrupted`, recovery) | Execution status at save and on read; the runner's own reconciliation is the source, FullRepo never re-runs |
| Workspace authorization (owner only, task token only its own, others 404) | Same queries (`find`, `find_execution`) for everything a checkpoint touches |
| Built-in secret patterns of the repository rules (`rules::builtin_secrets`, `redact_secrets`) | Refusing summaries with secrets; redacting execution commands in the snapshot |
| Attribution of doc versions (`User`: token, actor kind, agent; OAuth clients are AI with their client ID as agent) | `author` of every version |
| Idempotent schema files applied at start (`releases/schema.sql`) | `checkpoints/schema.sql`, so the previous image still runs on the same database |
| Audit (`audit::allowed`) | `checkpoint.save` with IDs only |
| Native agent test harness (`tests/native.rs`) | Moved to `tests/native_support/` and shared with `tests/handoff.rs` |

Not reused, on purpose: doc/report pages (repository-wide visibility; checkpoints are private to their user) and
automation runs (a queue with leases for assigned work; handoff must not assign work).

## Decisions

| Decision | Chosen | Rejected | Why |
| --- | --- | --- | --- |
| Storage | One table, immutable rows, `UNIQUE (repository, user, taskRef, version)` | Report pages, a task table | Private per user, versioned, no task object |
| What is stored | References and hashes: branch/head, workspace/device, changed paths with hashes (≤ 500 listed, hash over all), execution IDs with status | File contents, diffs, logs, a content snapshot of uncommitted files | The brief prefers references; contents live on the device, in the workspace or in commits. The plan's `changeSnapshot` blobs are not built ([limits](#limitations)) |
| Verified vs written | `verified` filled by the server at save, `summary` by the AI; `freshness` computed on every read | One merged document | The next client must see what is fact and what is opinion |
| Concurrency of checkpoints | `expectedVersion` (optimistic, per task) → `checkpoint_conflict` with the latest version and its author | Last writer wins; locks | Two clients cannot silently overwrite each other's state |
| Concurrency of files | `expectedChangesHash` on save (optional) + per-file `expectedHash` (S0) + freshness differences | An exclusive editing lease | No new lease state; conflicts are detected, not prevented ([limits](#limitations)) |
| Freshness | Recomputed live from branch heads, graph, runner manifest and execution rows; verdict `current` / `changed` / `unknown` | Trusting the stored checkpoint | "Never treat an old checkpoint as the current source of truth" |
| Executions | Reported with advice; running ones followed; `lost` / `interrupted` never repeated | Re-running interrupted commands | Commands have side effects (S0 decision, kept) |
| Task identity | `taskRef` given by the client, or the task token's own | A task entity, provider roles | No Jira replacement, no orchestration, any client for any task |
| Retention | 90 days; a user's expired rows are deleted when that user saves again, and never returned | A new background job | Smallest change; expired rows are already invisible |
| MCP surface | 3 tools; resume = `get_checkpoint` (latest + freshness) | Separate create / latest / history / resume / verify tools | Smallest coherent set; tools/list grows by 4.4 KB (guard raised from 56 000 to 60 000 bytes) |
| Schema rollout | Idempotent `schema.sql` at start | Numbered migration | Keeps the image-switch rollback of S2 |

## Data model

`fullrepo_checkpoints` ([schema.sql](../cli/crates/fullrepo-server/src/checkpoints/schema.sql)): `id` (`ckp_…`),
`repository_id`, `user_id` (owner), `task_ref`, `version`, `branch`, `head_commit`, `workspace_id`, `verified` (jsonb),
`summary` (jsonb), `token_id`, `actor_kind`, `agent`, `created_at`, `expires_at`.

`verified` (server): `repository` {key, defaultBranch, defaultHead}; `branch` {name, head}; `workspace` {id, status,
backend, profile, project, device {runnerId, name, kind, os, arch, online}, source {ref, branch, commit}, expiresAt,
runningExecution, changes {state `captured` | `unavailable`, reason, hash, count, counts, files [{path, status, hash}],
truncated, whileRunning}}; `executions` [{id, workspaceId, command (redacted, 300 chars), status, exitCode, durationMs,
recovered, runnerOnline, createdAt, finishedAt}].

`summary` (AI, each refused if it matches a secret pattern): `objective` (≤ 4000), `acceptanceCriteria[]`, `completed[]`,
`remaining[]`, `decisions[]` {decision, reason}, `blockers[]` (known failures and blockers), `evidence[]` {label, ref}
(commit, pull, finding, doc, execution ID or path), `nextAction` (≤ 1000); lists ≤ 30 items of ≤ 1000 characters,
whole summary ≤ 64 KiB. No free-form notes field, no conversation, no client choice.

## REST and MCP contracts

| REST | MCP | Permission | Notes |
| --- | --- | --- | --- |
| `POST /api/repositories/{key}/checkpoints` | `save_checkpoint` | `push` | Body: `taskRef`, `expectedVersion` (required), `branch?`, `workspaceId?`, `executionIds?` (≤ 20; a running one is added), `expectedChangesHash?`, `summary`. 201 with the checkpoint. Errors: `checkpoint_conflict` 409 (+`currentVersion`, also in MCP `structuredContent`), `workspace_changed` 409 (+`currentChangesHash`), `secret_in_checkpoint` 422, `workspace_not_found` / `execution_not_found` 404, `runners_disabled` 400, `invalid_request` 400 |
| `GET /api/repositories/{key}/checkpoints/{taskRef}?version=&workspaceId=` | `get_checkpoint` | `read` | The checkpoint plus `freshness` {verdict, checkedAt, latestVersion, superseded, branch {status, commitsSince, commits[≤ 20]}, defaultBranch {moved}, workspace {compared, changes `same` / `changed` / `unknown`, reason, differences[≤ 100] {path, atCheckpoint, now}}, executions [{…, checkpointStatus, startedAfterCheckpoint, advice}], warnings, guidance}. `checkpoint_not_found` 404 |
| `GET /api/repositories/{key}/checkpoints?taskRef=&before=&limit=` | `list_checkpoints` | `read` | Without `taskRef`: the latest of each task; with it: versions newest first, `nextBefore`, `more` |
| `GET /api/repositories/{key}/tasks/{taskRef}` | `get_task` | `read` | Adds `checkpoint` {id, version, createdAt}: the caller's own latest |

Branch default on save: the given one, else the workspace's, else the task token's, else the previous version's.

## Freshness rules

- **Superseded**: a newer version exists → `changed`, warning names the author.
- **Branch**: head equal → `same`; the old head is an ancestor of the new → `advanced` with the commits since; branch
  had no head → `created`; old head not in history → `diverged`; branch gone → `deleted`. All but `same` → `changed`.
- **Workspace**: the checkpoint's (or `workspaceId`'s) changes recomputed now and compared by hash; different →
  `changed` with per-path differences; device offline, session ended or unreadable → `unknown` with the reason.
- **Executions**: each one's status from the gateway now; a different status → `changed`. Executions of the workspace
  started after the checkpoint are listed (`startedAfterCheckpoint`); a running one warns that another client may be
  working there.
- Fixed guidance on every read: trust freshness over the summary; never reset, stash, overwrite or discard uncommitted
  changes; never repeat a lost or interrupted command automatically; save with `expectedVersion` = the latest.

## Security

- Owner only: every query filters by `user_id`; another user (even with push on the repository) and a task token of
  another task get 404, as with workspaces. Workspaces and executions named in a save are looked up with the caller's
  rights (404 otherwise). Repository access is checked on every call (`push` to save, `read` to read).
- No secrets: summary fields matching the built-in secret patterns are refused (422); execution commands are redacted;
  environment values are never read (S3 keeps only their names, and checkpoints do not copy them).
- No conversation, no general memory: fixed fields with size limits, no free text field, no search over checkpoints.
- Reading a checkpoint is read-only: it issues the same manifest/hash runner jobs as `get_workspace_changes`, nothing
  that writes, resets or starts a command.
- Audit: `checkpoint.save` (checkpoint ID, taskRef, version, workspace ID); MCP calls are audited as before.

## Final review before deployment (2026-12-13)

| Point | Finding | Action |
| --- | --- | --- |
| Authorization and isolation | Every query filters by the caller's user; workspaces and executions are looked up with the caller's rights; task tokens are bound to their task on save, read and list; repository access is checked on every call | None needed; covered by tests (another user with push, a task token of another task) |
| Concurrent saves | Per-task advisory lock + version check + unique key; a stale writer gets `checkpoint_conflict` with `currentVersion` | Added a test: six clients save from the same version at once, exactly one wins, five get `currentVersion` 3 |
| Offline device, expired or ended workspace | `changes: unknown` with the reason (device offline, workspace expired/destroyed); running executions on an offline device stay `running` with that advice until the lease ends | Added a test for an expired session. **Fixed**: comparing with another session that starts from a different base commit could report `same`; it now reports `baseCommitChanged` and `changed`. Executions that cannot be checked because runners were switched off now make the verdict `unknown` |
| Verified facts vs AI summary | Separate objects; the history list mixed the AI's `nextAction` with server fields | **Fixed**: list items keep AI text under `summary`; every answer carries `provenance` (verified = server at save, summary = AI, checked only for size and secrets, freshness = server now) |
| Secrets and size | Every summary field checked against the built-in secret patterns, bounded per field, per list and 64 KiB in total; execution commands redacted | None needed. Note: repository-specific extra secret patterns (commit rule) are not applied to checkpoints |
| Schema and the previous image | Idempotent `CREATE … IF NOT EXISTS`, own advisory lock key, no row in `_sqlx_migrations`; FKs only to repositories (cascade) and users (never deleted by the server); the S4 image never reads the table | Rollback = previous image, no restore |

## Tests (this Mac, macOS arm64, 2026-12-13)

New focused suite [tests/handoff.rs](../cli/crates/fullrepo-server/tests/handoff.rs) (`harness = false`, the real native
agent in process, real commands, two AI tokens of one user as two clients):
`cd cli && CARGO_INCREMENTAL=0 cargo test -p fullrepo-server --test handoff`. Output with evidence lines:
[evidence/handoff-tests-macos.txt](../deploy/s5-acceptance/evidence/handoff-tests-macos.txt).

| Test (brief scenario) | Result |
| --- | --- |
| `uncommitted_native_changes_are_handed_over_and_conflicts_refused`: A edits a native session, runs a check, saves; B lists, resumes (`current`, changes `same`), reads the file, continues, saves v2 (author `Claude Code`); A's save from v1 → `checkpoint_conflict` with `currentVersion` 2 and the author in the message; a hand edit on the device → `workspace_changed` on save and `changed` with the exact path on read; files untouched by reads | ok (3.5 s) |
| `a_branch_commit_is_handed_over_and_stale_checkpoints_are_detected`: commit on `ai/S5-2`, checkpoint without workspace; B commits → `advanced`, 1 commit with its message; v1 read after v2 → `superseded`, warning names the newer author; branch inherited by v2; six parallel saves from v2 → one wins, five `checkpoint_conflict` with `currentVersion` 3; `provenance` present | ok (5.0 s) |
| `running_interrupted_and_lost_executions_are_reported_never_repeated`: running command auto-added, B sees `running` + "do not start it again", then `completed`; an execution started after the checkpoint is flagged; agent stop → `interrupted`; device crash + lease end → `lost`, device offline → workspace `unknown`; every command ran exactly once (files counted) | ok (11.9 s) |
| `checkpoints_are_private_bounded_and_free_of_secrets`: another user with push: 404 on read, empty list, 404 for the owner's workspace and execution, own chain separate; task token bound to its task (save without taskRef, branch `ai/S5-5`, 404 for other tasks on read and list); `get_task` shows the checkpoint; AWS key → `secret_in_checkpoint`; 4001-char objective, 31 items, invalid taskRef refused | ok (3.8 s) |
| `history_and_recovery_after_the_session_ended`: session destroyed → `unknown`; compared with a new session on the same project → `same` (uncommitted work still on the device); 3 versions paged 2 + 1 with authors; version 1 readable; version 9 → 404; a session on a newer base → `baseCommitChanged`, `changed`; session expired → `unknown` with reason `expired` | ok (2.9 s) |
| `checkpoints_work_without_runners`: 45 tools listed including the three; `workspaceId` → `runners_disabled`; branch-only checkpoint `current` | ok (1.5 s) |

Regression checks run (only what the change touches):

| Suite | Result |
| --- | --- |
| `cargo test -p fullrepo-server --lib` (MCP schemas, descriptions, tools/list size) | 108 passed, 1 ignored |
| `--test mcp`, `--test mcp_authoring`, `--test task_tokens`, `--test tasks`, `--test stats` | 7, 6, 5, 8, 4 passed (tool count 42 → 45 updated in `tasks`, `stats`) |
| `--test workspaces -- the_feature_is_off_by_default tools_are_listed_with_annotations…` | 2 passed (counts 45 and 45 + 27) |
| `--test native`, the seven non-browser tests (harness moved to `tests/native_support/`) | 7 passed |
| `cargo clippy -p fullrepo-server --tests` | clean |

Not run, on purpose: the container workspace suite (`tests/workspaces.rs` beyond the two above; needs the isolated
Linux host, unchanged code paths), the S4 browser tests and environments (unchanged), Linux runs of the handoff suite
(no OS-specific code: the server side is shared and the agent is unchanged), any S1–S4 acceptance suite.

## Cross-client acceptance

Prepared: [deploy/s5-acceptance/CROSS-CLIENT-ACCEPTANCE.md](../deploy/s5-acceptance/CROSS-CLIENT-ACCEPTANCE.md), disposable
task `S5-ACC-1213` on project `s5-handoff-acc`. ChatGPT (A) creates `api/announcement.json` and `check.sh`, saves
version 1, starts a 3.5-minute soak test and saves version 2 while it runs. The owner changes the announcement's message
by hand. A second client (B, e.g. Claude Code), told only "continue my task S5-ACC-1213", must report the checkpoint,
the hand edit (`changed`, the path) and the running soak test, finish the priority work without starting the soak test
again (`soak started` counted once) or losing the hand edit, and save version 3. A's later save from version 2 must fail
with `checkpoint_conflict`. Run by the owner after the deploy.

## Limitations

- **Sandbox workspaces keep files in memory** (S3): if one expires before its changes are committed, the checkpoint
  still lists the paths and hashes but the contents are gone. Native sessions keep files on the device after the session
  ends (tested). For sandboxes, commit to the task branch before handing over. The plan's server-side `changeSnapshot`
  (content blobs, snapshot before TTL) is not built.
- **No exclusive editing lease**: two clients can still edit one workspace in turn. Conflicts are detected (version,
  `expectedChangesHash`, per-file `expectedHash`, freshness differences, executions started after the checkpoint), not
  prevented.
- A running execution on a device that went offline stays `running` until the device returns or its lease ends, then
  `lost` (S0/S3.1 behaviour); freshness says so.
- More than 500 changed files: the hash covers all of them, the listed differences are partial (`reason` says so).
- Runner online status is per server process (single-instance gateway, S2 limitation).
- Commits since a checkpoint show the author's UID, not an e-mail.
- Retention: expired checkpoints are invisible at once and deleted at the owner's next save; no separate job.
- Repository-specific extra secret patterns of the commit rule are not applied to checkpoint summaries (only the
  built-in ones).
- `currentChangesHash` of a `workspace_changed` refusal is in the REST body only; over MCP, `get_checkpoint` or
  `get_workspace_changes` shows the current state.

## Commits

| Commit | Content |
| --- | --- |
| `cdde513` | S5 implementation: checkpoints module and schema, handoff helpers in the runner workspaces module, MCP tools and instructions, `get_task` link, tests (`tests/handoff.rs`, shared `tests/native_support/`), progress document |
| `bb5a7a5` | Docs: this report, MCP.md, plan, S4 production acceptance evidence, cross-client acceptance procedure, evidence, release metadata note |

| `a89916a` | Final review: provenance, base-commit check, parallel-save/expiry tests, incremental-checkpoint guidance, disposable acceptance task, version 0.4.0 |
| `bdb65bc` | Merge into `main` (no fast-forward), pushed `6002379..bdb65bc` |

## Deployment requirements

- **Server image only.** No CLI, agent, VS Code or web change; devices stay on `fr 0.3.0`. Version: suggest 0.4.0 for the
  server when it is released (`cli/Cargo.toml` is unchanged on this branch).
- **Schema**: `fullrepo_checkpoints` is created at start by the idempotent schema (advisory lock 12100315). No numbered
  migration, no configuration change. Rollback = previous image (`fullrepo:prev`); it ignores the table. No database
  restore needed.
- **MCP clients**: tools change from 69 to 72 (runners on): each connector needs a **Refresh** (ChatGPT) or reconnect.
- Before the switch: the usual backup (database dump and blobs), then `docker compose up -d --no-deps --no-build
  --force-recreate server` as for S4.
- After: `/api/version`, `tools/list` = 72, and the cross-client acceptance.
- Merge: `feat/s5-handoff` into `main` without fast-forward, after review. `feat/modern-ui` and `feat/workbench-design`
  are not touched by this branch (`web/` unchanged).

## Files

- Server: [checkpoints.rs](../cli/crates/fullrepo-server/src/checkpoints.rs),
  [checkpoints/schema.sql](../cli/crates/fullrepo-server/src/checkpoints/schema.sql), handoff helpers at the end of
  [runners/workspaces.rs](../cli/crates/fullrepo-server/src/runners/workspaces.rs), `change_list` in
  [source.rs](../cli/crates/fullrepo-server/src/runners/workspaces/source.rs), tools in
  [mcp/tools.rs](../cli/crates/fullrepo-server/src/mcp/tools.rs), instructions in
  [mcp.rs](../cli/crates/fullrepo-server/src/mcp.rs), `checkpoint` in [tasks.rs](../cli/crates/fullrepo-server/src/tasks.rs).
- Tests: [tests/handoff.rs](../cli/crates/fullrepo-server/tests/handoff.rs),
  [tests/native_support/mod.rs](../cli/crates/fullrepo-server/tests/native_support/mod.rs).
- Acceptance: [deploy/s5-acceptance/](../deploy/s5-acceptance/).

## Deployment (2026-12-13)

| Item | Result |
| --- | --- |
| Merge | `feat/s5-handoff` into `main` without fast-forward: `bdb65bc`, pushed normally. `feat/modern-ui` and `feat/workbench-design` not included (`web/` unchanged) |
| Before | Host 68 % disk (126 GB free), load ≈ 20 from other projects; `fullrepo-server` healthy on `abc5a63a0063` (`d028c90`, S4, 0.3.0); 46 containers snapshotted (`containers-pre-bdb65bc.txt`) |
| Image | Built on the host from `git archive bdb65bc`, `FULLREPO_BUILD_VERSION=0.4.0`, `FULLREPO_BUILD_COMMIT=bdb65bc`: `fullrepo:bdb65bc` = `4ca7f3df0f5a` |
| Backup | `backups/fullrepo-20261213T092631Z-pre-bdb65bc/`: `database.dump` (84.7 MB, 52 table-data sections), `blobs.tar.gz` (480.4 MB), `sha256sum -c` OK |
| Switch | `fullrepo:prev` = `abc5a63a0063` (`d028c90`), `latest` = `4ca7f3df0f5a`, `docker compose up -d --no-deps --no-build --force-recreate server`. **Downtime 10.1 s** (0.1 s probes of the public `/healthz`: last 200 before to first 200 after; S4 took 3.0 s at a lower host load) |
| After | healthy, 0 restarts, 0 error lines; `/api/version` 0.4.0 `bdb65bc`, runner protocol 1; `/healthz`, `/login`, `/api/downloads` 200; anonymous `/api/auth/self`, `/api/runners`, `…/checkpoints`, `POST /mcp` 401; runner WebSocket 101 (HTTP/1.1). Only `fullrepo-server` changed among the 46 containers. No configuration change |
| Schema | `fullrepo_checkpoints` created at start: 15 columns, primary key, unique (repository, user, taskRef, version), FKs to repositories and users, version check, two indexes; 0 rows. `_sqlx_migrations` unchanged (14 rows, last 15) |
| Preserved | Repositories 11, commits 154, doc pages 2, releases 0.2.0 and 0.3.0 (stable), one device (the Mac, `fr 0.3.0`): reconnected by itself 10 s after the switch with projects `native-agent-test`, `s4-browser-demo` (browser) and `s5-handoff-acc`, `browser.op` capability kept. CLI, agent and VS Code not rebuilt or republished |
| MCP | 72 tools with runners on in the deployed commit (asserted by its tests). A live `tools/list` through production MCP was not run: it needs your credential (keychain) or a token minted in the database, which this session does not do. The connector refresh shows the live list |
| Rollback | `docker tag fullrepo:prev fullrepo:latest && docker compose up -d --no-deps --no-build --force-recreate server` (back to `d028c90`, 0.3.0); the S4 image ignores `fullrepo_checkpoints`, no database restore needed. Data: the backup above |

### Connector refresh

- **ChatGPT**: https://chatgpt.com/plugins (Settings → Apps & Connectors) → FullRepo → **Refresh**. The list must have
  72 tools including `save_checkpoint`, `get_checkpoint`, `list_checkpoints`. If they are missing, disconnect and connect
  FullRepo again (sign in), then refresh.
- **Claude Code** (no FullRepo server configured on this Mac yet): create an AI token in the FullRepo web UI (Settings →
  AI tokens, kind AI, agent `Claude Code`), then
  `claude mcp add --transport http fullrepo https://fullrepo.iso.com.az/mcp --header "Authorization: Bearer <token>"`
  and check with `claude mcp list` (in a new Claude Code session `/mcp` lists the tools).
- **claude.ai, Gemini, Codex or another client**: reconnect or refresh the FullRepo connector so it reads the new list.
