# AI Coding: S0 report

Date: 2026-12-11. Base commit `b4afe93`. Everything below is uncommitted: nothing was committed, pushed or deployed.
Companion documents: [plan](AI-CODING-PLAN.md), [threat model](AI-CODING-THREAT-MODEL.md),
[client compatibility](AI-CODING-MCP-COMPATIBILITY.md).

## Result

The workflow is feasible on the FullRepo side. Through MCP alone, with an AI token, a client created an isolated
workspace on a user-owned runner, wrote code and a test, got a real failure (exit code 1), fixed the code, got a real
pass (exit code 0) and removed the workspace.

**Review of 2026-12-11 (owner):** ChatGPT Plus to FullRepo connectivity is confirmed. The owner's Plus account has the
FullRepo plugin connected, and real chats called the repository tree, source, project context, search, commit and branch
tools. It is no longer a blocker, although OpenAI's help page names only Business and Enterprise/Edu.

Still **unverified** in a real ChatGPT session, each on its own:

1. The new write tools (S1) and their confirmations.
2. The workspace and execution tools (S0).
3. Images: OpenAI support calls tool-returned images reaching the model not guaranteed.

## Findings

### FullRepo

- MCP tools are a thin adapter over REST, so one permission check serves both. The new tools follow the same rule.
- Atomic server-side commits, branch and pull request creation exist in REST but not in MCP. S1 is therefore small.
- The permission model has owners, members, token overrides and task tokens, but no teams or organizations. Runners are
  private to one user.
- The automations queue was not reused for commands: it retries jobs and hands instructions to an agent, while a
  command must not run twice.
- 31 versus 39 tools: production served 31 tools from 3 to 4 December (phase K) and 39 since, and the server filters
  nothing. A tool list stored by ChatGPT before 4 December would explain the difference. That is a **hypothesis**: the
  live plugin was not inspected. How to check and refresh it:
  [procedure](AI-CODING-MCP-COMPATIBILITY.md#getting-new-tools-into-an-existing-plugin).

### AI Hub (commit `f874ab0`, read only, not modified)

- It has a suitable runner protocol: outbound WebSocket, Ed25519 identity, signed jobs, acknowledgements, leases.
  FullRepo's gateway speaks a subset of it.
- Interoperability was checked with the unmodified AI Hub `station` binary: it enrolled, authenticated and stayed
  connected for 20 s. FullRepo lists it as `unsupported` and gives it no work, because it has no sandbox.
- Two security findings for AI Hub's owner. `exec.run` is documented as always sandboxed but runs `/bin/sh` on the host
  with the station's account. The job signature does not cover the target runner, so a job could be replayed to another
  runner of the same hub. FullRepo signs the runner ID as part of the input.
- Its Playwright browser runner is the candidate for S4.

## Decisions

| Decision | Why | Alternative |
| --- | --- | --- |
| Speak runner protocol v1 | No second, incompatible protocol; proven by the interoperability check | A new protocol or polling over HTTP |
| New runner binary | `station` trusts its operator and has host and Docker tools | Adding a sandbox to `station` (belongs to AI Hub) |
| Files live only inside the container | No host path exists that a traversal or link could reach | Bind mount with path checks |
| Lost executions are reported, not retried | Commands have side effects | Automatic retry, as AI Hub does |
| Workspace = one user, one repository, one runner | All three rights are checked on every call | Access by ID |
| Off by default, tables outside the migrations | A production deploy of this code changes nothing | Numbered migration now |

## What was implemented

New: crate `cli/crates/fullrepo-runner` (protocol, identity, sandbox, agent, CLI); in `cli/crates/fullrepo-server`:
`src/runners.rs`, `src/runners/workspaces.rs`, `src/runners/schema.sql`, `src/mcp/tools/workspace.rs`,
`src/image_probe.rs`, `tests/workspaces.rs`.
Changed: `src/lib.rs`, `src/main.rs`, `src/config.rs`, `src/mcp.rs`, `src/mcp/tools.rs`, the Cargo manifests and lock
file, and a pointer in `docs/MCP.md`.

11 MCP tools (`list_runners`, `create_workspace`, `get_workspace`, `read_workspace_file`, `write_workspace_file`,
`start_execution`, `get_execution`, `get_execution_logs`, `cancel_execution`, `destroy_workspace`, `get_image_probe`) and
their REST endpoints: see [API contracts](AI-CODING-PLAN.md#api-contracts). Without `FULLREPO_RUNNERS_ENABLED=true` the
server has the same 39 tools, no new routes and no new tables (tested).

Run it locally:

```sh
export FULLREPO_RUNNERS_ENABLED=true FULLREPO_RUNNERS_SIGNING_KEY="$(openssl rand -base64 32)"   # server
# signed in through SSO: POST /api/runners/enrollments {"name":"my server","repositories":["key"]} -> enrollToken
docker pull python:3.12-slim                                                                     # runner host
FULLREPO_RUNNER_TOKEN=fre_... fullrepo-runner enroll --hub https://fullrepo.example
fullrepo-runner run
```

## Tests

macOS arm64, Docker Desktop 4.89 (engine 29.7.2), PostgreSQL 17, `python:3.12-slim`.

| Suite | Result |
| --- | --- |
| Workspace acceptance without containers | 6 passed |
| Workspace acceptance with real containers | 4 passed |
| Whole Rust workspace | 559 distinct tests passed, 3 of them on a second run (below) |
| REST contract | 234/234 |
| `clippy -D warnings`, `fmt --check` | clean |

An earlier version of this report said 613 and 610. That was a counting error: two runs wrote to one log file, and
seven suites were counted twice.

In the full run 3 tests failed because of the test environment. Two failed when the in-memory disk of the S0 database
filled up; all 8 tests of that file passed afterwards. The backup test calls `pg_dump` in a container with a fixed name
that S0 did not touch; it passed against the S0 database container. The web UI and VS Code extension were not changed or tested.

Reproduce: `cargo build -p fullrepo-runner && cargo test -p fullrepo-server --test workspaces -- --include-ignored
--nocapture --test-threads=1`. It prints the evidence quoted here.

### Functional acceptance (plan section 14)

| Step | Evidence |
| --- | --- |
| Create workspace, `calculator.py` with a bug, `test_calculator.py` | `status: ready`; returned hashes equal the SHA-256 of the content |
| Run tests | `exitCode: 1`, `AssertionError: -1 != 5`, `FAILED (failures=1)` |
| Read source, fix, run again | Write with the read hash accepted, with a stale hash `conflict`; `exitCode: 0`, `Ran 1 test`, `OK` |
| Verify and clean up | Final content equals the fix; container gone; later calls `workspace_not_ready` |
| Repeated request | The same `idempotencyKey` returned the same workspace and execution |
| Runner restarted, and killed with `SIGKILL` during a command | Files still there, orphaned command stopped, execution `lost` |

### Security acceptance (plan section 15)

User B had every repository permission of user A, except ownership.

| Check | Evidence |
| --- | --- |
| B cannot discover A's runner | `list_runners` -> `[]` |
| B cannot claim A's work | B's key with A's runner ID -> close 4401; log and result for A's job from B's runner -> `job.revoked`, row unchanged |
| B cannot create on A's runner | `runner_not_found` |
| B cannot read, write, run, destroy | `workspace_not_found` for each; A's file and running command unchanged |
| B cannot read logs or cancel | `execution_not_found` |
| A's own task token on a workspace it did not create | Refused in the same way |
| Revoked token / revoked runner | HTTP 401 / disconnected, its sandboxes removed, reconnect refused |
| Path traversal, symbolic links | 6 path forms and 3 kinds of link refused for read and write; FIFO refused without hanging |
| Host, credentials, network | No host paths, no runner state, no engine socket; uid 10001, no capabilities; no credentials in the environment; `Network is unreachable` |
| Limits | Memory: exit 137. Disk: `No space left on device`. Processes: fork bomb stopped, count back to 5. CPU: `cpu.max 100000 100000`. Output: 64 KiB of 5 MB kept |
| Timeout | A detached process that ignores `TERM` stopped |
| Cancellation, offline status, TTL | `cancelled`; `offline`; one-minute workspace removed, the other kept |
| Cleanup touches one workspace | The second workspace and its file stayed |
| Audit | Enrollment, create, start, destroy and each MCP call recorded; no commands or file content in them |

### Image probe

Stage 1 (generated) and stage 2 (returned through MCP as an image block) are verified. Stage 3 (shown to the user) and
stage 4 (seen by the model) are **unverified** in every conversational client.

## Not verified

- Any real ChatGPT, Claude or Gemini chat session; a public HTTPS deployment; OAuth for the new tools.
- Linux hosts, rootless Docker, Podman. Only Docker Desktop's virtual machine was used.
- Actual container escape attempts, and load with many users or runners.
- Permission removed, or account disabled, while a workspace exists (implemented through the existing checks, not tested).
- The per-user workspace limit and the host memory reserve.
- Fallback of MCP 2026-07-28 clients to the older versions FullRepo speaks.

## Open incident: Docker Desktop crash

**Status: open, cause unknown.**

At 12:41:02 UTC the Docker Desktop virtual machine crashed while the `SIGKILL` and TTL test was running. Its own `initd`
process died with `SIGBUS` and the kernel panicked. The restart ended all running containers, including
**`lifehub2-postgres-1` and `lifehub2-keycloak-1`**, which do not belong to this work. S0 did not issue any command
against them, and left them stopped. To start them: `docker start lifehub2-postgres-1 lifehub2-keycloak-1`.

The cause is not established. The same panic is in Docker's log from that morning, before S0 started, and the test
passed unchanged in substance afterwards. The host was short of memory (5.3 of 6 GB swap in use). The load of the S0
tests may have contributed. Consequence: the container tests are not run on this
machine again. Further execution tests need a separate, isolated Linux test machine or virtual machine with its own
container engine and no other projects. S1 ran only one PostgreSQL test container here.

## Cleanup evidence

After the tests no container with the label `fullrepo.runner` or `fullrepo.s0` exists. The lists of containers, volumes,
networks and images equal those saved before the start. No runner or server process is left. No prune command was used.
The pre-existing untracked files (`.fullrepo/`, `.fullrepoignore`) are unchanged. No production system was contacted.

## Decisions after the review

1. **Checkpoints.** FullRepo gets no general AI memory and no conversation history. It may store only the technical
   state needed for workspace persistence and a safe handoff: uncommitted changes, execution references and task
   progress. Orchestration and provider-specific agent memory stay in AI Hub.
   See [plan](AI-CODING-PLAN.md#checkpoint-and-handoff).
2. **AI Hub reuse.** The protocol and safe components may be reused. Its host execution may not: code never runs outside
   the sandbox boundary.
3. **Test environment.** Heavy execution tests move to an isolated Linux environment (see the incident above).

## Next phase

S1 is done and waits for review: [S1 report](AI-CODING-S1-REPORT.md).
