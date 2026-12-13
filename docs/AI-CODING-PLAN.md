# AI Coding: architecture and plan

Date: 2026-12-11. S0 and S1 are in `main` at `010c3e4` and deployed with runners off (not pushed to `origin`).
Status tags used in this document: `existing` (in `main`), `implemented (S0)` (S0 PoC, off by default),
`planned` (future work), `unverified` (external client behavior not confirmed by test or official docs).

## Product vision

Enable conversational AI clients to inspect code, edit files, run tests, verify UI behavior, and open pull
requests against FullRepo repositories without requiring a local IDE (`planned`; execution PoC
`implemented (S0)`). FullRepo remains the source of truth for repositories, permissions, rules, audit logs,
and merge gates (`existing`). Untrusted or semi-trusted command execution runs in isolated sandboxes on
user-owned runners that connect outbound to FullRepo (`implemented (S0)`). Client-neutral MCP contracts
allow work to move between AI clients without vendor lock-in (`existing` design rule in
[AI-NATIVE-PLAN.md](AI-NATIVE-PLAN.md), handoff contract `planned`).

## Current implementation assessment

### Reused from FullRepo (`existing`)

- Core server in Rust (`axum`, PostgreSQL 17, disk blobs, SHA-256 content hashes), CLI `fr`, web UI, and
  VS Code extension.
- Stateless Streamable HTTP `POST /mcp` (JSON only, no sessions or SSE; versions `2025-03-26`,
  `2025-06-18` default, `2025-11-25`) dispatching in-process to REST handlers so permissions run once.
- Auth: Keycloak JWT (`aud = <base>/mcp`, scope `mcp:tools`), SSO-minted PAT (`fr_`), and scoped task
  tokens (one repo, one branch `ai/<taskRef>`, writable paths, expiry, parent/child revocation).
- Per-user repo permissions (10 flags: read, pull, push, create/delete branch, merge, create/delete tag,
  manage, bypass task policy), token overrides, path rules (read-only default, protected paths), merge
  gates, findings, secret scan, and `fullrepo_audit_events` (`mcp.call` without content).
- Code intelligence: 39 MCP tools covering search, docs, context, symbol index, dependency graph, impact,
  incremental context, and batch reads.
- Server-side authoring in REST only: `POST /api/repositories/{key}/commits` (atomic multi-file commit with
  `expectedParentCommit`, Base64 content, rules/path checks, secret scan), plus branch and PR creation.

### Missing or partial

- MCP authoring: `create_branch`, `commit_files` and `create_pull` are `implemented (S1)`, in `main` (`010c3e4`), deployed
  to production with runners off and accepted through ChatGPT Plus. See the [S1 report](AI-CODING-S1-REPORT.md).
- MCP `2026-07-28` (`server/discover`, `resultType`, `ttlMs`/`cacheScope`, no `initialize`): missing
  (`planned` in S2). Fallback via `400/-32600` is `unverified`.
- Connector tool mismatch: production ran 31 tools on 3 Dec before 39 tools deployed on 4 Dec. A stored tool list in
  ChatGPT is the likely cause (`unverified`). The server sends every tool with `listChanged: false`.
- Workspace checkout, commit and registry egress: `implemented (S3)`, not deployed. Persistent quota'd volumes and
  long-running services: not done.
- Multi-instance gateway, numbered runner migration, credential rotation, rootless Linux verification, and
  log retention job (`planned` in S2).
- Browser runner (`implemented (S4)`), handoff checkpoints (`implemented (S5)`, branch `feat/s5-handoff`, not deployed), and runner/workspace web UI
  (`planned` in S6).
- Client verification: ChatGPT Plus connects and uses the read tools (confirmed by the owner). Write tools, remote
  execution and image-to-model vision in ChatGPT are `unverified`; Claude OAuth flow and Gemini personal/Enterprise flows are `unverified`.

## Architecture

```mermaid
flowchart LR
    Client["AI client (MCP)"] -->|"POST /mcp (HTTPS)"| MCP["FullRepo MCP adapter"]
    MCP -->|"in-process call"| REST["FullRepo REST handlers"]
    REST -->|"signed job.assign"| GW["Runner gateway"]
    Runner["fullrepo-runner"] -->|"outbound WSS /runner/v1"| GW
    Runner -->|"docker run / exec"| Sandbox["Isolated sandbox container"]
```

All runner features sit behind `fullrepo.runners.enabled` / `FULLREPO_RUNNERS_ENABLED` (off by default,
`implemented (S0)`). When disabled, FullRepo exposes no runner routes, no workspace tools (39 tools total),
and creates no runner tables. Enabling requires `FULLREPO_RUNNERS_SIGNING_KEY` (32-byte Base64).

## Component responsibilities

| Component | Status | Responsibilities |
| --- | --- | --- |
| FullRepo MCP adapter | `existing` + `implemented (S0)` | Validate JSON-RPC, map tools to REST, enforce 120 calls/min, 30 s timeout, 1 MiB req / 256 KiB resp. |
| FullRepo REST & policy | `existing` + `implemented (S0)` | Authenticate caller, check repo/token/owner rules, audit events, persist state, enforce limits. |
| Runner gateway (`src/runners.rs`) | `implemented (S0)` | Enroll runners, verify Ed25519 challenge, maintain WebSocket leases, sign `job.assign`, reconcile orphans. |
| `fullrepo-runner` crate | `implemented (S0)` | Connect outbound over WSS, verify hub signatures, enforce owner `config.json` caps, drive sandbox. |
| Sandbox container | `implemented (S0)` | Run commands and `file_helper.py` with `O_NOFOLLOW`, no network, dropped caps, read-only root, cgroups. |
| Browser | `implemented (S4)`, branch, not deployed | Playwright Chromium in native sessions, driven by `fr agent`: screenshots the model can see, viewports, aria/layout inspection, interaction, console and network ([S4 report](AI-CODING-S4-REPORT.md)). |

## FullRepo and AI Hub boundaries

AI Hub (read-only reference, commit `f874ab0`, 3 Dec 2026; same owner, no license file) is a .NET 10
modular monolith with a Rust runner workspace (`runner-sdk`, `station`, `mock-hub`) and a Playwright
`browser-runner`.

- FullRepo never depends on AI Hub at runtime (`existing` / `implemented (S0)`).
- What to share: the wire protocol contract (subset of `contracts/runner/PROTOCOL.md`, `implemented (S0)`).
  Extraction of a shared `runner-protocol` crate is deferred until S7 (`planned`).
- Owner decision (2026-12-11): the protocol and safe components may be reused, host execution may not. Code never runs
  outside the sandbox boundary. FullRepo gives no work to a runner without the sandbox tools.
- Why `station` is not reused: its `exec.run` runs `/bin/sh` on the host without CPU/memory/network limits,
  and it exposes `docker.*` and host file roots (trusted-operator model).
- Protocol hardening in S0: `job.assign` signature includes `runner_id` to block cross-runner replay (AI Hub
  omitted runner, limits, and secrets).
- Browser (S4): FullRepo drives Playwright itself through the native agent; no AI Hub component is used
  ([S4 report](AI-CODING-S4-REPORT.md#decisions)).

## Decisions and alternatives

| Decision | Chosen (`implemented (S0)`) | Alternative rejected | Rationale |
| --- | --- | --- | --- |
| Wire protocol | Reuse runner protocol v1 subset | Invent new protocol | Keeps S7 AI Hub interop viable; verified with v1 signature vector. |
| Job dispatch | Push over outbound WebSocket | Poll `automations` queue | Automations queue is for retried agent jobs; commands need low latency and no retries. |
| Workspace files | Helper inside container (`O_NOFOLLOW`) | Host bind mount | Prevents host path traversal, symlink escape, and FIFO traps. |
| Lost executions | Terminal `lost`, never retried | Automatic retry | Commands have side effects; caller decides whether to re-run. |
| Ownership scope | Bound to user + repo + runner | Shared pool or org scope | FullRepo has no teams/orgs; containers are not safe for hostile multi-tenancy. |
| Rollout gating | Feature flag + `schema.sql` | Numbered migration in S0 | Zero footprint when off; becomes numbered migration in S2. |

## Runner lifecycle

1. Enrollment token (`implemented (S0)`): SSO person with `push` on every target repo calls
   `POST /api/runners/enrollments` (`{name, repositories[]}`). Server issues a one-time `fre_` token valid
   for 15 min. PATs are rejected (HTTP 403).
2. Key registration (`implemented (S0)`): `fullrepo-runner enroll` generates an Ed25519 keypair and calls
   `POST /runner/v1/enroll`. Second use of the token returns 401.
3. Session (`implemented (S0)`): `fullrepo-runner run` opens outbound `GET /runner/v1` (WSS), completes
   Ed25519 challenge/auth, and keeps a 60 s lease with 15 s pings and `seq`/`ack`. Close codes: `4401`
   (auth failed or revoked), `4409` (replaced by a newer connection), `4400` (protocol error).
4. Policy enforcement (`implemented (S0)`): runner validates host engine (cgroups, seccomp, non-rootful
   unless `allow_rootful_engine`; Docker Desktop counts as VM-isolated) and caps every job to local
   `config.json` limits (`max_workspaces` 2, 1 CPU, 512 MB RAM, 128 PIDs, 64 MB disk, 600 s exec, 4 h TTL,
   1 MiB logs, 512 MB host reserve). Server can only ask for less.
5. Revocation (`implemented (S0)`): `DELETE /api/runners/{id}` disconnects the runner, triggers sandbox
   removal, and rejects reconnects (`4401`). In multi-instance deployments, other nodes detect revocation on
   the next 15 s ping until S2 adds shared gateway routing (`planned`).

## Workspace lifecycle

States (`implemented (S0)`): `creating` -> `ready` -> `destroying` -> `destroyed`, plus `failed` and
`expired`. Execution states: `running` -> `completed` (inspect `exitCode`), `failed`, `timed_out`,
`cancelled`, or `lost`.

1. Creation (`implemented (S0)`): server checks limits (`FULLREPO_RUNNERS_MAX_WORKSPACES_PER_USER`, default
   3) and sends signed `workspace.create` with `idempotencyKey`. Runner starts container (`--network=none`,
   `--read-only`, `--cap-drop=ALL`, `no-new-privileges`, `--user=10001`, `--pull=never`, tmpfs `/workspace`
   `noexec` and `/tmp`, no mounts, no env secrets).
2. Execution (`implemented (S0)`): one execution per workspace at a time. On exit, timeout, or cancel, the
   runner kills all remaining processes in the container (verified against `setsid` ignoring `SIGTERM` and
   fork bombs).
3. Orphan reconciliation (`implemented (S0)`): on every runner connection, before it gets new work, the server sends
   `workspace.reconcile` with active workspace IDs; the runner destroys unlisted containers, and a
   workspace the runner no longer has becomes `failed`. `fullrepo-runner cleanup` removes all of this runner's
   containers by hand. If a runner disconnects mid-execution, the execution becomes `lost` and is never
   retried.
4. Expiry and destroy (`implemented (S0)`): TTL is 1-240 min (default 60). Supervisor expires overdue
   workspaces and sends `workspace.destroy`; the runner also removes them by its own clock when the server is away. Explicit destroy removes only the target container.

## Authorization

Every request checks current repository permission, `workspace.user_id = caller`, same repository, and
runner state (not revoked, owned by caller, allowed for that repository). Task tokens may only access
workspaces they created. Non-owners receive HTTP 404 (same as nonexistent). Platform admins get no
shortcut (`implemented (S0)`). Another normal token of the same user can access the workspace, enabling
cross-client handoff (`implemented (S0)`).

| Operation | Caller type | Repo permission | Additional checks (`implemented (S0)`) |
| --- | --- | --- | --- |
| Create runner enrollment | SSO person only | `push` on all listed repos | PAT rejected (403); AI actors cannot enroll. |
| List own runners | Owner | None | Not for task tokens. |
| Revoke runner | Owner, not an AI actor | None | Runner owned by caller; others get 404. |
| List repo runners | Owner | `read` | Filtered to caller's non-revoked runners for repo. |
| Create workspace | Owner (normal or task) | `push` | Runner owned by caller, allowed on repo, under quota. |
| Get workspace / logs | Owner | `read` | Same repo; task token must match creator token. |
| Read workspace file | Owner | `read` | Same repo; task token must match creator token. |
| Write file / run / cancel | Owner | `push` | Same repo; task token must match creator token. |
| Destroy workspace | Owner | `read` | Same repo; task token must match creator token. |
| Get image probe answer | Any person, not an AI actor | None | Used by human to verify client vision. |

Extension path (`planned` after stronger sandboxes such as gVisor, Kata, or Firecracker): FullRepo has no
teams or organizations (`existing`), so repository-authorized or shared runners will use a `planned`
`fullrepo_runner_grants` table `(runner_id, repository_id, grantee_user_id NULLABLE, granted_by,
created_at, revoked_at)` managed by runner owner plus repo `manage` permission. Hostile multi-tenant
sharing remains blocked on standard containers.

## Sandbox provider abstraction

To decouple `fullrepo-runner` from Docker and Python-only images (`implemented (S0)`), S2-S3 introduce a
`planned` `SandboxProvider` Rust trait (S0 has one concrete `Sandbox` struct with these operations):

```rust
// planned: cli/crates/fullrepo-runner/src/sandbox.rs
pub trait SandboxProvider: Send + Sync {
    async fn capabilities(&self) -> Result<ProviderCapabilities>;
    async fn create(&self, spec: WorkspaceSpec) -> Result<SandboxHandle>;
    async fn destroy(&self, id: &WorkspaceId) -> Result<()>;
    async fn list(&self) -> Result<Vec<SandboxHandle>>;
    async fn exec(&self, id: &WorkspaceId, req: ExecRequest) -> Result<ExecOutcome>;
    async fn file(&self, id: &WorkspaceId, op: FileOp) -> Result<FileOutcome>;
    async fn kill_all(&self, id: &WorkspaceId) -> Result<()>;
}
```

- `capabilities()` reports cgroups, seccomp, rootless/VM status, exec-capable volumes, and isolation tier
  (container vs microVM) so the runner can refuse unsafe hosts before accepting jobs (`planned`).
- `file()` replaces the S0 `file_helper.py` dependency with a small static binary or provider-native
  `O_NOFOLLOW` helper so non-Python images work (`planned` in S3).

## Data model

S0 tables live in [src/runners/schema.sql](../cli/crates/fullrepo-server/src/runners/schema.sql) (`implemented (S0)`, applied only
when runners are enabled; becomes numbered migration `0016` in S2, `planned`; note `0013` is unused).

| Table | Status | Key fields and notes |
| --- | --- | --- |
| `fullrepo_runner_enrollments` | `implemented (S0)` | Hashed `fre_` token, `user_id`, `name`, `repository_ids`, `expires_at`, `used_at`. |
| `fullrepo_runners` | `implemented (S0)` | `id`, `user_id`, `name`, Ed25519 public key, `capabilities`, `revoked_at`, `last_seen_at`. |
| `fullrepo_runner_repositories` | `implemented (S0)` | `runner_id`, `repository_id`: whose code the owner lets this runner execute. |
| `fullrepo_workspaces` | `implemented (S0)` | `id`, `user_id`, `repository_id`, `runner_id`, `task_token_id`, `profile`, `status`, `limits`, `idempotency_key`, `expires_at`. |
| `fullrepo_executions` | `implemented (S0)` | `id`, `workspace_id`, `command`, `status`, `exit_code`, `lease_expires_at`, `timeout_seconds`, `idempotency_key`. |
| `fullrepo_execution_logs` | `implemented (S0)` | `execution_id`, `seq`, `stream`, `text` (capped at runner limit; retention job `planned` S2). |
| `fullrepo_audit_events` | `existing` + S0 | Records enrollment, create, start, destroy, and `mcp.call` IDs; never stores commands or file content. |
| `fullrepo_runner_grants` | `planned` | Repository and user grant bindings for shared runners (requires stronger isolation). |
| `fullrepo_checkpoints` | `implemented (S5)` | Immutable numbered handoff state per (repository, user, taskRef): server-verified branch/workspace/executions plus bounded AI summary ([S5 report](AI-CODING-S5-REPORT.md)). |

## API contracts

REST endpoints (`implemented (S0)` unless marked):

- `GET /api/runners`, `POST /api/runners/enrollments`, `DELETE /api/runners/{id}`.
- `GET /api/repositories/{key}/runners`.
- `POST /api/repositories/{key}/workspaces` (`{runnerId, profile="python", ttlMinutes 1..240 default 60,
  idempotencyKey}`).
- `GET /api/repositories/{key}/workspaces/{id}`, `POST .../workspaces/{id}/destroy`.
- `GET /api/repositories/{key}/workspaces/{id}/files`, `POST .../workspaces/{id}/files` (optimistic
  concurrency via content hash; conflict on stale hash).
- `POST /api/repositories/{key}/workspaces/{id}/executions` (`{command, timeoutSeconds 1..600 default 120,
  idempotencyKey}`).
- `GET /api/repositories/{key}/executions/{id}?waitSeconds=0..20`, `GET .../executions/{id}/logs?after&limit&stream`,
  `POST .../executions/{id}/cancel`.
- `GET /api/image-probe/{seed}` (not for AI actors: returns the expected number and shapes).
- Runner endpoints: `POST /runner/v1/enroll`, `GET /runner/v1` (WebSocket).
- Existing authoring REST (`existing`, in MCP since S1): `POST /api/repositories/{key}/commits`,
  branch creation, and pull request creation.

## MCP contracts

S3 (`implemented (S3)`) adds `list_workspace_files`, `search_workspace`, `edit_workspace_file`, `delete_workspace_file`,
`get_workspace_changes` and `commit_workspace`, and extends `create_workspace` (`ref`, `network`, `limits`),
`start_execution` (`workingDirectory`, `env`, `network`, `maxOutputBytes`) and `read_workspace_file` (`encoding`): 17
workspace tools, 59 in total when enabled. Contracts: [S3 report](AI-CODING-S3-REPORT.md#mcp-tool-contracts).

Existing FullRepo exposes 39 tools (`existing`). S0 adds 11 workspace tools when enabled (`implemented (S0)`
in [src/mcp/tools/workspace.rs](../cli/crates/fullrepo-server/src/mcp/tools/workspace.rs)):

| Tool | Hints | Notes (`implemented (S0)`) |
| --- | --- | --- |
| `list_runners`, `get_workspace` | `readOnlyHint: true` | Discover user's runners and workspace state. |
| `read_workspace_file` | `readOnlyHint: true` | Returns plain-text UTF-8 content and content hash (no Base64). |
| `get_execution`, `get_execution_logs` | `readOnlyHint: true` | Supports `waitSeconds` (0-20) and `after`/`limit`/`stream` pagination. |
| `get_image_probe` | `readOnlyHint: true` | Returns 480x320 ~1.2 KB PNG image block to test client vision. |
| `create_workspace`, `write_workspace_file` | write (default) | Plain-text writes with hash check; `idempotencyKey` on create. |
| `start_execution`, `cancel_execution` | write (default) | Async start with `idempotencyKey`; cancel terminates process tree. |
| `destroy_workspace` | `destructiveHint: true` | Removes container and marks workspace `destroyed`. |

S1 adds three tools to the normal registry, 42 in total (`implemented (S1)` in
[src/mcp/tools/authoring.rs](../cli/crates/fullrepo-server/src/mcp/tools/authoring.rs)): `create_branch`, `commit_files` and
`create_pull`. Contracts: [S1 report](AI-CODING-S1-REPORT.md#mcp-tool-contracts). All tools respect the FullRepo limits
(120 calls/min, 30 s call timeout, 1 MiB request, 256 KiB response).

## Browser and artifact architecture

S4 implemented the browser for native sessions (`fr agent`, the owner's own machine), branch `feat/s4-browser`, not
deployed: [S4 report](AI-CODING-S4-REPORT.md). A browser for sandbox workspaces is not built.

- The agent drives Playwright's Chromium with a profile per project; pages are limited to loopback and origins the
  device's owner lists.
- Primary verification output is structured text: aria/accessibility snapshot, console errors, and network
  failures. This avoids relying on model vision in clients where tool-returned images are not guaranteed to
  reach the model (ChatGPT image-to-model path is `unverified` and flagged at risk by OpenAI Support).
- Screenshots and traces are stored as workspace-bound artifacts served only through authenticated FullRepo
  endpoints checked with the same workspace access rule (never public or pre-signed open URLs).
- Optional fallbacks for visual checks: return compact PNG image blocks (subject to client size limits),
  allow human upload/paste, or render via a display-only MCP Apps widget.

## Checkpoint and handoff

`implemented (S5)` on branch `feat/s5-handoff`, not deployed: [S5 report](AI-CODING-S5-REPORT.md). The design below was the
plan; the report lists where the implementation differs (references and hashes instead of content snapshots, no editing
lease, no snapshot before TTL).

Owner decision (2026-12-11), which narrows decision 7 of [AI-NATIVE-MN-PLAN.md](AI-NATIVE-MN-PLAN.md): FullRepo builds no
general AI memory and no conversation history. It may store only the technical state that workspace persistence and a
safe development handoff need: uncommitted changes, execution references and task progress. AI orchestration and
provider-specific agent memory stay in AI Hub.

A checkpoint is therefore a versioned record of one workspace. Its text fields are short, have a fixed purpose and a size
limit, and expire with the record. There is no free-form notes field, no search over past checkpoints as a knowledge
base, and no client name ([AI-NATIVE-PLAN.md](AI-NATIVE-PLAN.md) decisions 7 and 8 still hold: no task object).

| Field | Filled by | Purpose (`planned`) |
| --- | --- | --- |
| `checkpointId`, `createdAt`, `expiresAt` | Server | Identity and retention lifecycle. |
| `repository`, `branch`, `baseCommit`, `workspaceId` | Server | Exact repo/workspace binding (no client name). |
| `taskRef` | Server (from token) or client | Correlates with external task reference without a task object. |
| `workspaceSnapshotHash`, `executionIds`, `findingIds` | Server | Auditable evidence of state, test runs, and findings. |
| `version`, `previousVersion` | Server | Checkpoints are immutable and numbered; a write names the version it continues. |
| `currentBranch`, `headCommit` | Server | Where committed work is. |
| `changeSnapshot` | Server | Uncommitted files as content-addressed blobs (path, hash, deleted), taken while no execution runs. |
| `testResults` | Server | Taken from executions (command, exit code, time), never typed by the client. |
| `requirements`, `acceptanceCriteria` | Client | What was asked, so the next client need not read the old conversation. |
| `completed`, `remaining`, `nextAction` | Client | State of the work and the recommended next step. |
| `decisions`, `blockers` | Client | Only those the open work depends on. Lasting decisions belong in project docs. |

Handoff mechanics (`planned`):
- Cross-client continuity uses the existing rule that another normal token of the same user can access the
  workspace (`implemented (S0)`).
- Parallel work runs in separate workspaces on separate branches; conflicts are caught via workspace file
  hashes (`implemented (S0)`) and `expectedParentCommit` on commit (`existing`).
- One execution at a time per workspace, and file writes compare hashes (`implemented (S0)`). An exclusive editing
  lease per credential, with takeover by the same user, is `planned`: S0 does not stop two clients from editing in turn.
- A client that disappears changes nothing: the workspace stays until its TTL (`implemented (S0)`). The server takes a
  change snapshot before the TTL ends, so a provider usage limit cannot destroy progress (`planned`).
- The user chooses which client continues. FullRepo never assigns work to a provider.
- Retention: server expires checkpoints and execution logs on a configurable TTL job (`planned`).

## Token efficiency

- Reuse `existing` code intelligence tools (`get_repo_map`, `get_code_context`, `get_dependencies`,
  `find_references`, `get_impact`, `get_changes_since`, `check_freshness`, `read_files`) before opening a
  workspace or reading whole files.
- Keep execution polling cheap with `get_execution(waitSeconds=0..20)` (`implemented (S0)`), avoiding tight
  poll loops while staying under the 30 s MCP call timeout (`existing`).
- Bound output via `get_execution_logs(after, limit, stream)` and the runner's 1 MiB log cap
  (`implemented (S0)`), keeping payloads well below the 256 KiB MCP response limit (`existing`).
- Return plain-text files over MCP instead of Base64 (`implemented (S0)` for workspaces, `implemented (S1)` for
  `commit_files`).
- Future benchmarks (`planned` S8) compare a dedicated coding client without FullRepo, the same with FullRepo,
  conversational MCP development, a cross-client handoff, and parallel workspaces. They record task success,
  correctness, test results, regressions, security findings, context size, tool calls, time, and tokens and cost only
  where the provider reports them. They also measure end-to-end token count, MCP round-trip count, wall-clock
  latency and failure rate across small bugfix, multi-file refactor, and UI-check tasks on real clients.

## Implementation phases

### S1: MCP authoring (`implemented (S1)`, reviewed and deployed 2026-12-11)
- Scope: `create_branch`, `commit_files` and `create_pull` as adapters over the existing REST handlers.
- Accepted by tests: branch, atomic multi-file commit, pull request; stale parent, foreign user, weaker token, task
  branch, path and rule refusals ([S1 report](AI-CODING-S1-REPORT.md)).
- Closed 2026-12-12: the [real ChatGPT Plus write test](AI-CODING-S1-REPORT.md#production-acceptance-result) passed in
  production. Python tests were not executed and runtime execution stays disabled.

### S2: Production hardening and operations
- Status 2026-12-12: `implemented (S2)`, **closed**: accepted within the single-server, single-owner trust model on a
  separate Linux environment with rootless engines of two OS users, merged into `main` and pushed, **not deployed**, runners stay off ([S2 report](AI-CODING-S2-REPORT.md)). Done: key
  rotation (runner and hub), owner binding, persisted replay guard, container verification, one engine per runner,
  access withdrawal, retention, execution rate limit, redaction. Not done: numbered migration (rejected, breaks rollback),
  multi-instance gateway, audit UI page, Podman, MCP `2026-07-28`. Final review 2026-12-12: six defects fixed (races
  around start/destroy, withdrawal, rate and connect/revoke; expiry; container checks), both intermittent test
  failures explained, HTTPS with certificate validation accepted, deviations from this plan listed in the
  [S2 report](AI-CODING-S2-REPORT.md#differences-from-the-approved-s0-architecture).
- Scope (`planned`): convert [src/runners/schema.sql](../cli/crates/fullrepo-server/src/runners/schema.sql) to numbered migration
  `0016`; hub signing key and runner key rotation; audit UI page; per-user/repo quotas and rate limits; stop running executions when access is withdrawn;
  log/command retention job; multi-instance gateway routing and immediate cross-node revoke; test and
  verify rootless Linux Docker/Podman engine; replace post-restart 25 s replay window with durable nonce.
- Acceptance criteria: zero-downtime migration; two server instances route jobs and propagate revokes
  immediately; rootless Linux passes the S0 isolation and limit suite (`tests/workspaces.rs`).
- Precondition: an isolated Linux test environment with its own container engine. Container tests are not run on a machine
  with other projects (open incident in the [S0 report](AI-CODING-S0-REPORT.md#open-incident-docker-desktop-crash)).
- Also in S2: MCP `2026-07-28` (`server/discover`, `resultType`, `ttlMs`/`cacheScope`).
- Depends on: S0 (`implemented (S0)`).

### S3: Repository workspaces and controlled execution
- Status 2026-12-12: `implemented (S3)`, accepted and merged into `main` (`679a38c`), **not deployed**, runners stay off
  ([S3 report](AI-CODING-S3-REPORT.md)). Done: workspace from an exact commit (server-side materialization over the
  runner protocol), file list/search/edit/delete, changes and diffs, `commit_workspace` through the S1 commit path,
  execution working directory, private environment, output budget, exec-capable in-memory workspace, static helper in
  approved images (Python, Node.js, Rust, PHP), runner-mediated registry egress. Not done: quota'd persistent volume
  (the workspace stays in memory), long-running services, the `SandboxProvider` trait (one Docker provider).
- Scope (`planned` before S3): trusted server-side or runner-fetched repo checkout into workspace and commit/PR from
  workspace via FullRepo rules; quota'd exec-capable volume (replacing tmpfs `noexec`); allowlisted egress
  proxy for package installs; background services/long-running processes; static file helper for non-Python
  images; `SandboxProvider` trait.
- Acceptance criteria: compiled binary runs inside workspace; dependency install works only for allowlisted
  hosts; edits commit to branch via `expectedParentCommit` with secret scan; non-Python image passes file
  and exec tests.
- Depends on: S1, S2.

### S3.1: Universal Native Agent
- Status 2026-12-12: `implemented (S3.1)`, merged (`6d087bf`), **deployed** and accepted in production with ChatGPT Plus
  ([S3.1 report](AI-CODING-S3.1-REPORT.md), [usage](NATIVE-AGENT.md)). The user's own computer or development server
  as a second execution backend of the same runner protocol: `fr agent` (setup, share, start, stop, status,
  end-sessions, autostart) in the Rust CLI; a native workspace is a session on a shared directory; the S2/S3
  workspace and execution tools, plus terminals with input, output kept on the device and read in ranges, ranged
  file reads and recovery of commands after an agent restart. Off by default on the server and per project on the
  device. Sandboxes (S3) unchanged and still available.
- Depends on: S2, S3.

### S3.2: Release, distribution and deployment metadata
- Status 2026-12-13: `implemented (S3.2)`, merged (`5ec1283`) and **deployed** (4.1 s downtime), 0.2.0 published
  ([S3.2 report](AI-CODING-S3.2-REPORT.md), [usage](RELEASES.md)). Semantic versions with stable/beta channels and
  declared compatibility; immutable SHA-256-checked release assets on the user's own server; public downloads of one
  configured repository (`/api/downloads`, `/install.sh`, Homebrew formula); `fr self-update` with rollback that keeps
  credentials and agent state and restarts a running agent without stopping its commands; prebuilt CLI for macOS and
  Linux (arm64, x86_64) and Windows (CLI only, not run); VSIX; `release/components.toml` deployment metadata with
  `fullrepo-release status`. No GitHub or CI service required.
- Depends on: S3.1.

### S4: Browser and visual testing
- Scope (`implemented` on branch `feat/s4-browser`, acceptance pending): a browser in native sessions through
  `fr agent` and Playwright; seven MCP tools for navigation, screenshots (desktop, tablet, mobile), aria/text/HTML/layout
  inspection, interaction, console and network. Screenshots stay on the device; bounded copies are returned
  ([S4 report](AI-CODING-S4-REPORT.md)). Not built: a browser for sandbox workspaces, server-side artifact storage.
- Acceptance criteria: browser accesses workspace service over isolated network, blocks external origins,
  returns text snapshots and authenticated screenshots, and denies cross-user artifact access (404).
- Depends on: S3.

### S5: Development continuity and AI handoff
- Status 2026-12-13: `implemented (S5)` on `feat/s5-handoff`, **not merged, not deployed**
  ([S5 report](AI-CODING-S5-REPORT.md)). Three MCP tools (`save_checkpoint`, `get_checkpoint` with live freshness,
  `list_checkpoints`), REST under `/api/repositories/{key}/checkpoints`, idempotent schema, 90-day retention.
- Scope (`planned`): implement `fullrepo_checkpoints` table, REST/MCP read/write tools, server-populated
  evidence fields, and retention job.
- Acceptance criteria: Client A creates workspace, runs tests, writes checkpoint; Client B (same user,
  different token) reads checkpoint, verifies snapshot hash, continues work, and opens PR.
- Depends on: S3. Must stay inside the owner decision of 2026-12-11.

### S6: Management UI
- Scope (`planned`): runner enrollment wizard, active runner list and revocation, workspace/execution
  inspector, live log viewer, and artifact viewer in the existing web UI.
- Acceptance criteria: user enrolls and revokes a runner, inspects executions, and destroys a workspace
  from the browser without using the CLI.
- Depends on: S2, S3.

### S7: Optional AI Hub integration
- Scope (`planned`): extract shared `runner-protocol` crate from `cli/crates/fullrepo-runner` and AI Hub
  `runner-sdk`; align signed `job.assign` (including `runner_id` and limits) across both hubs.
- Acceptance criteria: shared crate passes conformance vectors in both repos; one runner binary enrolls
  against FullRepo or AI Hub with no runtime coupling between servers.
- Depends on: S2, owner license decision for AI Hub repo.

### S8: Final acceptance
- Scope (`planned`): end-to-end tests on ChatGPT, Claude, Codex, Claude Code, and Gemini Enterprise;
  verify image probe stages 3 (user display) and 4 (model vision); run token-efficiency benchmarks.
- Acceptance criteria: documented pass/fail matrix per client (auth, write confirmation, tool count,
  timeouts, image vision) and recorded benchmark metrics.
- Depends on: S1, S3, S4, S5.

## Final product acceptance target

A developer connects an MCP-capable conversational AI client to FullRepo, explores a repository with code
intelligence tools, spins up a sandboxed workspace on their own runner, edits code, runs tests and
Playwright checks, optionally hands off to another client, and opens a policy-checked pull request, with
every action audited and zero unapproved host access (`planned`).

## Non-goals

- Multi-tenant shared runners on standard Docker containers (unsafe against hostile code).
- Teams or organizations inside FullRepo (not part of the existing permission model).
- Agent memory, session storage, or a task-tracker object inside FullRepo.
- Client-specific branches, names, or schemas in FullRepo code or APIs.
- API-billed model connectors (OpenAI Responses API, Anthropic connector beta) as the primary target.
- Runtime dependency between FullRepo and AI Hub.

## Open questions for the owner

1. Checkpoints: decided on 2026-12-11, see [Checkpoint and handoff](#checkpoint-and-handoff).
2. Isolated Linux test environment: which machine or VM may be used for the S2 and S3 execution tests?
3. Vision fallback priority: given OpenAI's warning that tool-returned images may not reach the model,
   should S4 treat aria snapshots plus console/network logs as the primary verification contract?
4. Sandbox tier roadmap: do we need gVisor, Kata, or Firecracker (for shared/team runners) scheduled after
   S3, or are single-user runners sufficient for v1?
5. AI Hub licensing: what license applies to AI Hub before extracting the shared `runner-protocol` crate
   in S7?
6. Egress proxy policy: which package registries should be allowlisted by default in S3, and should runner
   owners control the allowlist locally?
7. Retention period: what default retention window should S2 apply to `fullrepo_executions` and
   `fullrepo_execution_logs`?
