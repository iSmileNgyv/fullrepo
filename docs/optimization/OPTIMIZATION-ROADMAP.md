# Optimization roadmap (revised after O0)

Date: 2026-12-13. Based on [O0-ARCHITECTURE-AUDIT.md](O0-ARCHITECTURE-AUDIT.md) and
[O0-EFFICIENCY-BASELINE.md](O0-EFFICIENCY-BASELINE.md).

**What the evidence says:**
- FullRepo's per-call cost is small: about 6–13 ms per MCP round trip, and about 0.4 s for a no-op command
  end to end.
- The cost is the **number of client turns and write confirmations**, at about 9 s per turn in ChatGPT, plus
  missing project configuration.
- So the order is:
  1. fix the project setup, which needs no platform code;
  2. collapse turns (O1);
  3. remove the structural blockers: services, bulk file operations, artifacts;
  4. events and interface work last.

## 1. Decision summary

| Proposed phase | Decision | New position |
| --- | --- | --- |
| — (new) **P0 Project setup** | **Add**, outside platform code | First: share the real checkout, local auth stack, real-API Playwright suite, cleanup script |
| O1 Universal Batch Execution | **Retain**, narrowed: server-driven sequential steps + start-and-wait; adds `durationMs` to the MCP audit | 1 |
| O2 Bulk Read and Context | **Combine** with O3 and the workspace part of O10 | 2 (O2/3) |
| O3 Bulk Write and Patch | **Combine** with O2 | 2 (O2/3) |
| O4 Controlled Parallel Execution | **Fold into O5**: services remove the main need; parallel sessions already exist | — |
| O5 Project Profiles and Services | **Retain** services; **reduce** profiles to detected scripts (no new config language) | 3 |
| O6 HTTP Client and Batch API Testing | **Remove** as a platform feature (SSRF surface); use project scripts in O1 batches | — |
| O7 Browser Batch and Journeys | **Split**: secret-safe input now (into O5); `browser_batch` later, only if O12-lite shows the need; journeys belong to the project's Playwright suite | 6 (optional) |
| O8 Artifacts and Structured Results | **Retain**, small; structured step results are part of O1 | 4 |
| O9 Persistent Events and MCP Events | **Retain**, split into O9a (execution events into existing webhooks) and O9b (MCP Events webhook mode) | 7a / 8 |
| O10 Smart Context and Incremental Caching | **Remove** as a phase: repository side exists; `knownHash` for workspace reads moves to O2/3; no server-side agent memory (boundary rule) | — |
| O11 MCP Interface Optimization | **Retain**, after the new tools exist | 5 |
| O12 Real AI Acceptance Benchmark | **Retain**, run in two sizes: O12-lite after O1 and after O5, full at the end | continuous / 9 |

## 2. Dependency-ordered roadmap

```
P0 project setup ─┐
                  ├─► O1 batch + start-and-wait ─► O12-lite #1
                  │        │
                  │        ├─► O2/3 workspace bulk files
                  │        ├─► O5 services (+ secret-safe browser input, parallel via sessions)
                  │        │        └─► O12-lite #2
                  │        ├─► O8 artifacts
                  │        └─► O9a execution/batch webhook events ─► O9b MCP Events (needs 2026-07-28)
                  └─► O11 interface (after O1–O8 settle) ─► O7 browser_batch (only if needed) ─► O12 full
```

## 3. Phases

Per phase: existing implementation, gap, minimal extension, dependencies, security, compatibility, changes per
layer, acceptance tests, and expected improvement. A change marked "measured" is backed by the O0 baseline.
"Est." marks an estimate.

### P0 — Project setup (no platform code)

- **Existing:**
  - `docker-compose.yml` (server + PostgreSQL);
  - `deploy/keycloak/register-clients.sh`, which targets the shared identity stack;
  - `web/tests` against a fixture server.
- **Gap:**
  - the FullRepo checkout is not shared, and the share in use has `browser:false`;
  - no self-contained local realm;
  - no UI suite against the real Rust API;
  - no cleanup script.
- **Minimal extension:**
  1. The device owner runs `fr agent share ~/IdeaProjects/FullRepo --name fullrepo --allow-exec --allow-browser`.
  2. Add `deploy/local-test/compose.yml`: PostgreSQL + Keycloak with `--import-realm` of a test realm and a test user.
     Add `scripts/test-stack.sh up|down|status`, which takes a run ID label (`com.fullrepo.run=<rid>`) so
     `down` removes only its own containers, volumes and networks.
  3. Add `web/tests/real/*.spec.ts`, a Playwright project. Its `globalSetup` logs in through Keycloak with
     credentials from a local, git-ignored env file and saves `storageState`. It visits all routes and writes
     `report.json` (page errors, console errors, failed requests, overflow checks) and screenshots.
- **Security:**
  - the test user exists only in the local realm;
  - credentials stay in a git-ignored env file on the device;
  - nothing points at production.
- **Compatibility:** none affected.
- **Acceptance:**
  - `scripts/test-stack.sh up && … && down` leaves `docker ps --filter label=com.fullrepo.run=<rid>` empty;
  - the real-API suite passes locally.
- **Expected improvement:**
  - steps 6–7 and 12–16 of the workflow become about 3 executions instead of dozens of calls (*est.*);
  - the browser tools are needed only for debugging.

### O1 — Batch execution and start-and-wait (detailed in [O1-IMPLEMENTATION-PLAN.md](O1-IMPLEMENTATION-PLAN.md))

- **Existing:**
  - `start_execution`, `get_execution` (long-poll ≤ 20 s), idempotency, recovery without re-run;
  - one execution per workspace.
- **Gap:**
  - N commands cost 2N calls and N confirmations;
  - shell scripts lose per-step results.
- **Minimal extension:**
  - `run_batch` (write) and `get_batch` (read). Up to 20 steps run sequentially by the server as ordinary
    executions, with `stopOnError` per step and a bounded structured summary.
  - `cancel_execution` accepts `batchId`.
  - Optional `waitSeconds` on `start_execution` and `run_batch`.
  - `durationMs` in the MCP audit.
- **Dependencies:** none.
- **Security:**
  - permission, workspace state, native `exec` flag, token revocation and rate checks are re-run before each step;
  - a `lost`/`interrupted` step stops the batch and is never re-run;
  - commands are redacted before storage as today; env values are never stored.
- **Compatibility:**
  - additive tools and parameters;
  - no runner protocol change, so 0.3.x agents work;
  - existing tools unchanged.
- **Changes:**
  - server: table, driver, REST routes, MCP tools;
  - CLI and agent: none;
  - web: optional batch view (deferred).
- **Acceptance:** see the plan, §9.
- **Expected improvement (measured on local stack):**
  - 10 commands: 20 → 1–2 calls, 3.65 s → about 0.5 s of FullRepo time;
  - confirmations N → 1.
  - In ChatGPT at about 9 s per turn, the 21-command session's turn overhead drops from about 6 min to under 1 min
    (*est.*).

### O2/3 — Workspace bulk file read/write

- **Existing:**
  - single-file workspace read, edit and write with `expectedHash`;
  - agent `fs.read_many` (`protocol.rs:64`), already used by the server for change detection.
- **Gap:**
  - N files cost N calls, and N confirmations for writes;
  - no `knownHash` on workspace reads.
- **Minimal extension:**
  - `read_workspace_files`: ≤ 20 paths or ranges and a total byte budget, over `fs.read_many`.
  - `knownHash` per item, which returns `unchanged`.
  - `edit_workspace_files`: ≤ 50 files, each with edits or content and `expectedHash`.
    1. Pre-flight: hash every file first; any mismatch refuses the whole call.
    2. Apply in order.
    3. On an I/O error, stop and report `applied`/`notApplied`. A native filesystem has no rollback, which is stated
       in the response.
- **Dependencies:** O1 (shared bounded-summary helpers).
- **Security:** same `Access::Push` and no-follow `fsops` checks per file; per-file path validation.
- **Compatibility:**
  - additive;
  - `read_workspace_files` needs `fs.read_many`, advertised by sandbox and native runners since S3.
  - Write fallback: the server issues `fs.write` per file, so no agent change is needed.
- **Changes:** server and MCP only.
- **Acceptance:**
  - 20 reads in 1 call with a budget cut;
  - one hash mismatch refuses everything;
  - a symlinked path is refused;
  - task-token path rules are enforced per file.
- **Expected improvement:** 5 reads measured 5 → 1 call on the repository side; the same holds for workspaces.
  Writes: N confirmations → 1.

### O5 — Services, detected scripts, parallel via sessions, secret-safe browser input

- **Existing:**
  - long executions; several sessions per project;
  - process-group kill when a command ends (`native.rs`, about line 1202);
  - browser on loopback.
- **Gap:**
  - a dev server blocks the only slot, or escapes cleanup;
  - no readiness check;
  - typed passwords are model-visible.
- **Minimal extension:**
  - `start_execution` gains `service: true` plus `ready: {url | port | logPattern, timeoutSeconds}`.
  - Services are excluded from `executions_running_idx`: a new partial index allows ≤ 4 running services per
    workspace beside 1 normal execution.
  - They end on cancel, session end or TTL.
  - `get_workspace` lists services and detected entry points (`package.json` scripts, Makefile targets, compose
    services) as plain data. There is no new profile language.
  - `browser_interact` gains `valueFrom: {env: "NAME"}`, resolved on the device from the agent environment or a
    project env file the owner named at share time. It is never echoed or logged.
- **Dependencies:** O1 (status model); new agent capability `exec.service` for readiness probes on the device.
- **Security:**
  - readiness probes are loopback only;
  - services count toward the rate limit and the user's session cap;
  - `valueFrom` names are allow-listed per project by the device owner (`fr agent share --browser-secret NAME`).
- **Compatibility:**
  - old agents lack `exec.service`, so `service: true` is refused with a clear error;
  - the old behaviour is unchanged.
- **Changes:** server, MCP, agent (supervisor flag to keep the group until cancel, readiness probe), CLI `share`
  flag. Needs an agent release.
- **Acceptance:**
  - the dev server stays up while a batch runs tests in the same session;
  - session end kills it;
  - a readiness timeout reports `failed`;
  - a `valueFrom` secret is absent from the audit, logs and MCP responses.
- **Expected improvement:** removes the second session and the detach workarounds; enables one-session UI testing.
  The browser login no longer needs the model to know the password.

### O8 — Artifacts

- **Existing:** REST `/workspaces/{id}/artifact`, base64 reads ≤ 128 KiB, byte ranges, device-side screenshots.
- **Gap:** no listing or summary; reports and screenshots must be found by hand.
- **Minimal extension:**
  - O1 steps accept `artifacts: ["web/test-results/**/*.json", …]` (≤ 20 globs).
  - After the step, the server asks the agent (`fs.manifest` + `fs.hash`) for matching paths, sizes and sha256
    (≤ 200 entries), and stores them in the step result.
  - Retrieval uses the existing reads.
  - Retention: rows follow `retention_days`; files stay where the project wrote them (the native rule: never delete
    the owner's files).
- **Dependencies:** O1.
- **Security:** globs are confined to the workspace root; no following links; no content in summaries.
- **Compatibility:** additive.
- **Changes:** server and MCP.
- **Acceptance:** a Playwright run produces a manifest with hashes that match a later `read_workspace_file_range`
  with `wholeHash`.
- **Expected improvement:** the report step becomes 1 batch result + targeted reads, instead of exploratory
  listing (*est.* −5 to −10 calls per UI run).

### O11 — MCP interface

- **Existing:** 72 tools, 94 KB `tools/list`, readOnly and destructive hints.
- **Gap:** fixed context cost per session; Gemini Enterprise's 100-action cap is close once O1–O8 add about 6 tools.
- **Minimal extension:**
  - Shorten descriptions; target ≤ 60 KB.
  - Optional tool sets by URL: `/mcp` = all (unchanged), `/mcp?tools=core,exec,browser`. This is static per
    connection, so `listChanged` stays false.
  - Measure `structuredContent` duplication per client before changing it.
- **Dependencies:** O1–O8 (final tool set).
- **Security:** a tool set never widens permissions; REST checks are unchanged.
- **Compatibility:** the default endpoint is unchanged.
- **Acceptance:** catalogue size per set; every existing MCP test passes on `/mcp`.
- **Expected improvement:** −30 to −60 KB of fixed context per session (*est.*).

### O9a — Execution and batch events into existing webhooks

- **Existing:** signed webhooks with retries and an SSRF guard; 15 repository events.
- **Gap:** nothing fires when a long build or batch ends.
- **Minimal extension:** events `execution.finished` and `batch.finished` (ids, status, exit, duration; no output),
  emitted from `runners::finish` and the batch driver into the existing delivery queue.
- **Dependencies:** O1.
- **Security:** repository-scoped subscriptions; no output or commands in the payload.
- **Compatibility:** additive event names.
- **Acceptance:** webhook test with HMAC verification.
- **Expected improvement:** enables non-polling integrations: automations, Slack, and later O9b.

### O9b — MCP Events (webhook mode for ChatGPT Work chats and dots)

- **Verified protocol facts** (official, 2026-12-13):
  - SEP-3415 is Final; the extension is Beta.
  - Methods: `events/list`, `events/poll`, `events/stream`, `events/subscribe`, `events/unsubscribe`.
  - Capability `io.modelcontextprotocol/events`; protocol `2026-07-28` or later.
  - Each event type declares a non-empty subset of poll, push and webhook.
- **ChatGPT** (developers.openai.com/plugins/build/mcp-events):
  - **webhook delivery only**; available in Work chats on web, desktop with Cloud, and dots;
  - accepts `initialize`-era servers that declare `events` (example: `2025-03-26`) or `2026-07-28` with
    `server/discover`;
  - requires `whsec_` secrets, callback verification by a challenge, Standard Webhooks signing
    (`webhook-id.timestamp.body`), HTTPS callbacks with private-address blocking and no redirects, deterministic
    idempotent subscriptions, `refreshBefore`, and a 256 KiB body.
  - Custom MCP servers on dots: **unverified**.
- **Gap:** FullRepo has no events surface; its webhook signer is a different scheme.
- **Minimal extension:**
  - declare `events`;
  - `events/list` exposing `execution.finished` and `batch.finished` per repository;
  - `events/subscribe`/`unsubscribe` stored as a new webhook kind (`mcp_event`) in the existing webhook tables;
  - a Standard Webhooks signer beside the existing one;
  - verification challenge before activation;
  - authorisation re-checked at every delivery.
- **Dependencies:** O9a; ideally native `2026-07-28` support (separately planned).
- **Security:**
  - SSRF rules already exist;
  - events carry ids and status only (OpenAI: treat payloads as untrusted; no instructions inside);
  - delivery stops when access is revoked.
- **Compatibility:**
  - `initialize`-era capability addition is additive;
  - poll and push are not needed for ChatGPT and are deferred.
- **Acceptance:** a subscribe → verify → deliver → refresh → unsubscribe contract test; a ChatGPT Work-chat manual
  test.
- **Expected improvement:** removes polling turns for long builds only in ChatGPT Work chats and dots. Other
  clients are unaffected.

### O7 — `browser_batch` (optional)

- **Existing:** 7 single-operation browser tools.
- **Gap:** one call per click, but only for interactive debugging once P0 provides a suite.
- **Minimal extension:** `browser_batch`, a list (≤ 20) of existing operations; stop on the first failure; one
  screenshot at the end.
  - Agent: a new `browser.batch` capability, or the server loops over `browser.op`. The latter keeps the 25 s job
    limit per operation.
- **Dependencies:** O5 (`valueFrom`), O12-lite evidence.
- **Decision rule:** build it only if O12-lite #2 shows more than 10 browser calls per UI run after P0.

### O12 — Real AI acceptance benchmark

- **Existing:**
  - `benchmarks/final/2026-12-04` (AI task runs);
  - the O0 harness, `o0-evidence/bench.py` (local, scripted).
- **Plan:**
  - O12-lite after O1 and after O5: the same 16-step workflow in ChatGPT.
  - Metrics from the server audit (`durationMs` from O1): calls, confirmations (write calls), wall time, user
    interventions (manual log), leftovers (`docker ps --filter label=…`).
  - Full O12 at the end with Claude Code and Codex too.
- **Targets:**

  | Metric | Target |
  | --- | --- |
  | MCP calls for the 16-step workflow | ≤ 25 (from ≈ 45–60+ *est.*) |
  | Write confirmations | ≤ 8 |
  | Owner interventions besides approvals | 0 |
  | Leftover resources | 0 |

## 4. Explicitly not planned

- A custom package manager, Docker replacement, DAG workflow engine or test runner.
- An HTTP request tool on devices (SSRF and credential exfiltration).
- Any LLM call in FullRepo or FR Agent. Server-side agent memory or cache (boundary rule).
- Automatic retries of steps with uncertain outcome.
