# AI Coding: threat model

Date: 2026-12-11. Branch `main` at `b4afe93` (S0 changes uncommitted, not pushed or deployed).
Capability tags: `existing`, `implemented (S0)`, `planned`, `unverified`.

## Scope and trust boundaries

This threat model covers FullRepo remote execution and workspace tools via MCP and REST.
Feature gate: `FULLREPO_RUNNERS_ENABLED` (off by default, `implemented (S0)`).
When disabled, no runner routes, tables, or workspace MCP tools exist (39 `existing` tools).

```mermaid
flowchart LR
  Client["AI Client / User"] -->|"HTTPS /mcp (JWT, PAT, task token)"| Server["FullRepo Server (axum + PG 17)"]
  Server -->|"WSS /runner/v1 (signed job.assign)"| Runner["fullrepo-runner (owner host)"]
  Runner -->|"Docker engine (no net, ro root)"| Sandbox["Workspace Container (uid 10001)"]
  Sandbox -.->|"S3 planned: allowlist proxy"| Proxy["Egress Proxy (planned)"]
  Runner -.->|"S4 planned: Chromium context"| Browser["Browser Runner (planned)"]
```

Trust boundaries:
- **Client to server** (`existing`): stateless Streamable HTTP `POST /mcp`, 120 calls/min, 30 s timeout.
- **MCP to REST** (`existing`): thin in-process adapter; permissions are enforced once in REST.
- **Server to runner** (`implemented (S0)`): outbound WebSocket `GET /runner/v1`, Ed25519 auth, signed jobs.
- **Runner host to sandbox** (`implemented (S0)`): Docker container, no network, no mounts, uid `10001`.
- **Sandbox to external services** (`planned`): egress proxy in S3; same-origin browser-runner in S4.

## Assets

| Asset | Location | Sensitivity |
| --- | --- | --- |
| Source code and workspace files | PG 17, disk blobs (`existing`); container tmpfs (`implemented (S0)`) | High |
| Commands and execution logs | `fullrepo_executions`, `fullrepo_execution_logs` (`implemented (S0)`) | High |
| Auth tokens (JWT, `fr_` PAT, task) | Client and server (`existing`); never in sandbox (`implemented (S0)`) | Critical |
| Enrollment token (`fre_`) | Server DB, runner CLI (`implemented (S0)`) | High |
| Runner Ed25519 private key | Runner host (`implemented (S0)`) | High |
| `FULLREPO_RUNNERS_SIGNING_KEY` | Server env, 32-byte Base64 (`implemented (S0)`) | Critical |
| Runner host OS and Docker engine | Runner owner's machine (`implemented (S0)`) | Critical |
| Audit trail (`fullrepo_audit_events`) | PostgreSQL 17 (`existing` + `implemented (S0)`) | Medium |

## Threats and mitigations

"Tested in S0" means the named check ran against real containers or the real gateway. It does not mean a penetration
test: no kernel or container escape was attempted.

S0 tests ran on macOS arm64 (Docker Desktop 4.89, engine 29.7.2, `python:3.12-slim`) with two users via MCP.
See [src/runners.rs](../cli/crates/fullrepo-server/src/runners.rs), [src/runners/workspaces.rs](../cli/crates/fullrepo-server/src/runners/workspaces.rs),
and [tests/workspaces.rs](../cli/crates/fullrepo-server/tests/workspaces.rs).

| Threat | Mitigation | Status | Residual risk |
| --- | --- | --- | --- |
| Cross-user access | User+repo+runner check per call; 404 to others, no admin bypass | tested in S0 | Same-user token handoff allowed |
| IDOR | Ownership+repo+task-token match on all IDs; uniform 404 | tested in S0 | None within S0 scope |
| Cross-repository access | Repo permission and runner repo allowlist checked per call | tested in S0 | Broad runner repo list widens blast |
| Malicious repository content | Non-root read-only sandbox; repository settings cannot change limits | implemented, not tested | No checkout before S3; only self-written code ran |
| Command injection | Commands run inside isolated container; no shell in file ops | tested in S0 | Commands visible in host process list |
| Path traversal | Server and runner both refuse unsafe paths; 6 forms tried | tested in S0 | Ties S0 images to Python runtime |
| Symlink escape | Every path component opened with `O_NOFOLLOW`; FIFO blocked | tested in S0 | Non-Python helper needed for S3 |
| Sandbox escape | uid 10001, `CapEff 0`, `NoNewPrivs`, seccomp, ro root, no mounts | settings tested in S0, no escape attempted | Shared Linux kernel; rootless untested |
| Credential leakage | No env secrets or host mounts; publish creds stay server-side | tested in S0 | User-written secrets in logs or files |
| Runner impersonation | Ed25519 key + challenge/auth; wrong key gets close `4401` | tested in S0 | Stolen runner host key until revoked |
| Replay | Signed `job.assign` binds `runner_id` + 25 s deadline | implemented, not tested | 25 s window after runner restart |
| Unauthorized job claiming | Server rejects results from wrong runner with `job.revoked` | tested in S0 | Hub signing key compromise |
| Resource exhaustion | Memory/swap/CPU/PID/disk/log/timeout caps + per-user/runner cap | tested in S0 | tmpfs counts toward container memory |
| Network exfiltration | `--network=none`; `1.1.1.1` unreachable, no DNS | tested in S0 | Allowlist abuse once S3 proxy lands |
| SSRF | `--network=none` blocks egress in S0; S3 proxy + S4 same-origin | tested in S0 (no network) | Proxy bypass if DNS rebinding missed |
| Production service access | No network or prod creds in sandbox; S3 denies private ranges | tested in S0 (no network) | Runner host network if sandbox breaks |
| Stale authorization | Current repo perms and runner status checked on every request | implemented, not tested | Running exec continues until timeout |
| Revoked credentials | Revoked token -> 401; revoked runner -> `4401` + sandboxes wiped | tested in S0 | Active exec finishes on token revoke |
| Forged execution results | Only owning runner can post results; others get `job.revoked` | tested in S0 | Runner owner can forge own results |
| Malicious runner | Scoped to one owner and allowed repos; cannot claim other jobs | partly tested in S0 | Owner sees all data on their runner |
| Browser-based attacks | Reuse AI Hub Playwright runner: sandboxed, per-run, same-origin | planned | Model image visibility `unverified` |
| Prompt injection via tools | Write tools can commit and open pull requests, but never approve, merge, delete branches or change rules; a task token limits branch and paths | server side tested in S1 | Provider approval rules vary; `unverified` |
| Log/audit leakage | Audit stores IDs only, no commands or file content | tested in S0 | No DB retention job for exec logs |

## Private versus shared runners

- **Private runners** (`implemented (S0)`): owned by one SSO user and bound to explicit repositories.
  FullRepo has no teams or organizations (`existing`).
  Only the runner owner can schedule workspaces on that runner, and platform admins get no bypass.
- **Shared runners** (`planned`, explicitly deferred): standard Docker containers share a host kernel.
  Container isolation is not sufficient for hostile multi-tenant workloads.
  Shared runners are out of scope until stronger isolation (gVisor, Kata, or Firecracker) is added.
- **AI Hub station** (`existing`, read-only audit): runs `/bin/sh` on the host with Docker access.
  It is a trusted-operator runner and is not reused for FullRepo workspaces.

## Credential lifecycle

| Credential | Issuance | Storage and scope | Expiry and revocation |
| --- | --- | --- | --- |
| Enrollment token (`fre_`) | `POST /api/runners/enrollments`, SSO user with `push` (`implemented (S0)`) | Server hash + CLI input; PATs rejected (`403`) | 15 min TTL, single-use (`401` on reuse) |
| Runner Ed25519 key | Generated on runner during `enroll` (`implemented (S0)`) | Private key on runner host; pubkey on server | `DELETE /api/runners/{id}` -> `4401` + wipe |
| Hub signing key | `FULLREPO_RUNNERS_SIGNING_KEY`, 32-byte Base64 (`implemented (S0)`) | Server env only; signs `job.assign` | Manual rotation (`planned` rotation runbook) |
| MCP tokens (JWT, `fr_`, task) | Keycloak SSO (`existing`); task token scoped to 1 repo/branch | Client only; never passed to runner or sandbox | Expiry + parent/child revocation -> `401` |
| Publication credentials | Server-side commit/branch/PR via REST (`existing`, MCP `planned` S1) | Stay on server outside sandbox (`planned` S3) | Governed by existing repo perms and gates |

## Resource limits

Runner owner policy in `config.json` sets hard ceilings; the server can only request less (`implemented (S0)`).
Runners refuse engines without cgroup limits or seccomp, and rootful host engines unless `allow_rootful_engine`.

| Control | S0 default / ceiling | S0 test evidence |
| --- | --- | --- |
| Workspaces per user (server) | 3 (`FULLREPO_RUNNERS_MAX_WORKSPACES_PER_USER`) | implemented, not tested |
| Workspaces per runner (host) | 2 (`config.json`); host reserve 512 MB | Third workspace refused with `runner_full`; reserve not tested |
| Memory and swap | 512 MB ceiling; swap = 0 (`--memory` = swap) | 400 MB in 256 MB -> exit `137`; `swap 0` |
| CPU | 1 vCPU (`--cpus`) | Verified `cpu.max 100000 100000` |
| Process limit (PIDs) | 128 ceiling (`--pids-limit`) | Verified `pids.max 64`; fork bomb stopped |
| Workspace disk (`/workspace`) | 64 MB tmpfs, `noexec` | 40 MB in 16 MB -> No space left |
| Execution timeout | 120 s default, 600 s max; 1 exec at a time | Timeout killed `setsid` ignoring `TERM` |
| Workspace TTL | 60 min default, 240 min (4 h) max | One-minute workspace removed, the other kept |
| Execution logs | 1 MiB ceiling (`config.json`) | 5 MB output -> 65536 bytes kept |
| MCP request / response / rate | 1 MiB req, 256 KiB resp, 120 calls/min (`existing`) | Existing REST/MCP middleware |

## Network policy

- **S0 (`implemented (S0)`)**: containers run with `--network=none`.
  Only loopback (and kernel tunnel stubs) exist; `1.1.1.1` is unreachable and `host.docker.internal` fails DNS.
  No package installation or external HTTP calls are possible.
- **S3 (`planned`)**: per-workspace egress proxy with an explicit host allowlist for package registries.
  The proxy must resolve DNS itself and deny RFC 1918 private ranges, loopback, link-local,
  cloud metadata addresses (`169.254.169.254`), and non-allowlisted ports.
  Containers remain disconnected from the host LAN and have no direct internet route.
- **S4 (`planned`)**: browser-runner (reused from AI Hub) enforces per-run Chromium context and same-origin only.

## Residual risks

- **Runner owner trust**: the runner owner sees all workspace data on their machine and can forge results.
- **Hub signing key compromise**: allows code execution inside active sandboxes (not directly on runner hosts).
- **Rootless Linux untested**: S0 was tested only on macOS Docker Desktop VM; rootless Linux needs verification.
- **In-memory `noexec` workspace**: `/workspace` uses memory, is lost on restart, and cannot run compiled binaries.
- **Running execution on token revoke**: revoking a user token or repo permission stops new calls,
  but an active execution runs until its timeout unless the runner is revoked.
- **Single-process gateway state**: runner revoke close frames go through the handling instance;
  other instances learn on the next 15 s ping.
- **Replay window on restart**: runner keeps job state in memory, so restart replay relies on the 25 s deadline.
- **Log retention**: `fullrepo_executions` and `fullrepo_execution_logs` have no retention cleanup job yet.
- **Host process list**: execution commands are visible in the runner host's process list.
- **Rate limit granularity**: rate limiting applies per MCP call (120/min), not per execution cost.
- **Client confirmation and vision**: how ChatGPT Plus confirms write tools and whether its model sees tool images are `unverified`;
  see [AI-CODING-MCP-COMPATIBILITY.md](AI-CODING-MCP-COMPATIBILITY.md).

## Security acceptance requirements (S2-S4)

### S2: production runner platform (`planned`)
- [ ] Convert [src/runners/schema.sql](../cli/crates/fullrepo-server/src/runners/schema.sql) into a numbered migration.
- [ ] Run all container tests on an isolated Linux test environment, never next to other projects.
- [ ] Verify rootless Linux Docker engine enforcement and container isolation tests in CI.
- [ ] Test that removed repository permission and a disabled account stop access to an existing workspace.
- [ ] Add execution cancellation on token or permission revocation, or document bounded timeout SLO.
- [ ] Add a retention job for `fullrepo_executions` and `fullrepo_execution_logs`.
- [ ] Document and test `FULLREPO_RUNNERS_SIGNING_KEY` rotation without breaking active runners.

### S3: repository checkout, volumes and controlled egress (`planned`)
- [ ] Keep all commit, branch, and PR credentials on the server; never mount or inject them into sandboxes.
- [ ] Enforce path rules, protected paths, secret scan, and merge gates on commits that come from a workspace.
- [ ] Replace tmpfs `/workspace` with a quota-enforced volume so compiled binaries run without exhausting RAM.
- [ ] Remove the Python runtime dependency from `file_helper.py` while keeping `O_NOFOLLOW` traversal checks.
- [ ] Deploy per-workspace egress proxy with explicit allowlist; test blocks on private IPs and metadata endpoints.
- [ ] Persist recent job IDs across runner restarts to close the 25 s replay window.
- [ ] Add execution-level rate limits and multi-instance gateway revocation propagation.

### S4: browser verification and hardened isolation (`planned`)
- [ ] Integrate AI Hub Playwright browser-runner with per-run context, sandboxing, and same-origin enforcement.
- [ ] Verify text fallbacks (aria snapshot, console errors) so workflows do not depend on unverified model vision.
- [ ] Confirm `readOnlyHint` and `destructiveHint` prompts on each supported conversational client.
- [ ] Gate any future shared runner support on VM or microVM isolation (gVisor, Kata, or Firecracker).
