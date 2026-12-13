# AI Coding: threat model

Date: 2026-12-11, S2 update 2026-12-12 (branch `feat/s2-runners`, not deployed).
Capability tags: `existing`, `implemented (S0)`, `implemented (S2)`, `planned`, `unverified`.
Operational trust model and runner setup: [RUNNERS.md](RUNNERS.md). Evidence: [S2 report](AI-CODING-S2-REPORT.md).

## Scope and trust boundaries

This threat model covers FullRepo remote execution and workspace tools via MCP and REST.
Feature gate: `FULLREPO_RUNNERS_ENABLED` (off by default, `implemented (S0)`).
When disabled, no runner routes, tables, or workspace MCP tools exist (42 tools since S1).

**Supported trust model (S2).** A runner serves exactly one owner. Ordinary containers are not a boundary between mutually
untrusted people: different owners must not share a runner host, and each runner needs its own container engine (the
runner refuses an engine holding another runner's sandboxes). Shared or team runners remain unsupported until microVM or
gVisor isolation.

```mermaid
flowchart LR
  Client["AI Client / User"] -->|"HTTPS /mcp (JWT, PAT, task token)"| Server["FullRepo Server (axum + PG 17)"]
  Server -->|"WSS /runner/v1 (signed job.assign)"| Runner["fullrepo-runner (owner host)"]
  Runner -->|"Docker engine (no net, ro root)"| Sandbox["Workspace Container (uid 10001)"]
  Sandbox -.->|"S3: CONNECT over docker exec stdio, decided by the runner"| Runner
  Runner -.->|"S4: Playwright driver, native sessions only"| Browser["Chromium on the device"]
```

Trust boundaries:
- **Client to server** (`existing`): stateless Streamable HTTP `POST /mcp`, 120 calls/min, 30 s timeout.
- **MCP to REST** (`existing`): thin in-process adapter; permissions are enforced once in REST.
- **Server to runner** (`implemented (S0)`): outbound WebSocket `GET /runner/v1`, Ed25519 auth, signed jobs.
- **Runner host to sandbox** (`implemented (S0)`): Docker container, no network, no mounts, uid `10001`.
- **Sandbox to external services** (`implemented (S3)`): no interface; registry egress only through the runner's per-connection decision ([RUNNERS.md](RUNNERS.md#network-policy-and-dependency-installation)); browser in native sessions limited to loopback and listed origins (S4, branch).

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
| Browser-based attacks | Native sessions only, opt-in per project; own Chromium profile per project; top-level navigation limited to loopback and listed origins; credential headers and query values redacted; full artifacts stay on the device | tested on macOS (S4, branch) | Not a sandbox: Chromium runs as the device account; subresources are not origin-restricted; model vision verified in ChatGPT for probe images only |
| Prompt injection via tools | Write tools can commit and open pull requests, but never approve, merge, delete branches or change rules; a task token limits branch and paths | server side tested in S1 | Provider approval rules vary; `unverified` |
| Log/audit leakage | Audit stores IDs only, no commands or file content | tested in S0 | No DB retention job for exec logs |

### S2 additions

| Threat | Mitigation (`implemented (S2)`) | Residual risk |
| --- | --- | --- |
| Two owners on one engine | Runner refuses an engine with sandboxes of another runner ID (`allow_shared_engine` off) | Two engines on one host still share the kernel: one host per owner is an operational rule |
| Engine silently weakens a sandbox | Every created container is read back (`docker inspect`) and compared with all required restrictions; a mismatch removes it (`isolation_failed`) | Kernel or runtime bugs below what `inspect` shows |
| Job for another owner | The owner's UID is signed into every job; the runner refuses others (`wrong_owner`) | Hub signing key compromise |
| Replay after a runner restart | Accepted job IDs are written to the state directory before running; restored on start | Deleting the state file by the runner owner |
| Stolen runner key | Rotation by request or age (30 days); new key proves possession; old key dead once the new one signs in | A key stolen and used before the rotation |
| Hub signing key change | Previous key endorses the new key in `ready`; runners switch without re-enrolling | Runners offline for the whole window must re-enroll |
| Withdrawn access, running command | Supervisor round (5 s): disabled owner, push or task token gone, runner no longer allowed: execution cancelled, workspace removed, audited | Up to one round (about 5 s) of further execution |
| Lost acceptance | An execution not accepted within 30 s fails; jobs in pings or logs count as accepted | A runner that accepts and never reports again ends as `lost` after the lease |
| Secrets in output | Built-in credential patterns replaced by `[REDACTED]` in stored logs, errors and the stored command | Patterns are heuristics; a secret split across two chunks; custom formats |
| Execution flooding | Per-user limit of executions per minute (30) besides workspace and MCP limits | Cost per execution is bounded only by the runner's caps |
| Unbounded retention | Retention job (30 days): ended workspaces, finished executions, logs, old enrollment tokens | Audit events are kept |
| Execution started while its workspace ends | `start_execution` checks the workspace under a row lock in the inserting transaction; destroy, withdrawal and expiry take that lock; withdrawal ends the workspace before cancelling (final review) | None known; tested with 12 start/destroy races per run |
| Rate limit exceeded by parallel calls | The rate is counted under the user's row lock in the inserting transaction (final review) | Per user, not per runner or cost |
| Runner revoked while it connects | After registering the connection the server checks the runner and its owner again and closes with `4401` (final review) | None known |
| Man in the middle between runner and server | HTTPS/WSS with certificate validation for enrollment and connection; no option to disable it; private CA through the system store or `SSL_CERT_FILE` (tested: unknown CA and wrong name refused) | A CA trusted by the runner host issuing a certificate for the server's name |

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
| Runner Ed25519 key | Generated on runner during `enroll` (`implemented (S0)`) | Private key on runner host; pubkey on server | `DELETE /api/runners/{id}` -> `4401` + wipe; rotation by request or after 30 days (`implemented (S2)`) |
| Hub signing key | `FULLREPO_RUNNERS_SIGNING_KEY`, 32-byte Base64 (`implemented (S0)`) | Server env only; signs `job.assign` | Rotation without re-enrolling: previous key endorses the new one (`implemented (S2)`, [RUNNERS.md](RUNNERS.md#hub-signing-key-rotation)) |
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
- **S4 (branch `feat/s4-browser`)**: browser in native sessions; the device refuses top-level navigation outside loopback
  and the origins its owner listed ([NATIVE-AGENT.md](NATIVE-AGENT.md#browser)).

## Residual risks

- **Runner owner trust**: the runner owner sees all workspace data on their machine and can forge results.
- **Hub signing key compromise**: allows code execution inside active sandboxes (not directly on runner hosts).
- **Rootless Linux**: tested in S2 on Ubuntu 24.04 with Docker 29.1.3 rootless engines (cgroup v2, delegated
  `cpu memory pids`); Podman and other distributions are not tested.
- **In-memory workspace** (S3: exec allowed, `nosuid,nodev`): `/workspace` uses memory and is lost when the runner host reboots.
- **Registry egress** (S3): leaves from the runner host's network to the owner's listed hosts; an allowed registry is trusted
  as such (the TLS server name check stops other sites behind its address, not a compromised registry).
- **Running execution on access withdrawal**: since S2 stopped within one supervisor round (about 5 s). A revoked
  ordinary personal token is not tracked per workspace: the person's own access counts (task tokens are tracked).
- **Single-process gateway state**: runner revoke close frames go through the handling instance;
  other instances learn on the next 15 s ping.
- **Replay on restart**: closed in S2 by the persisted job IDs (deadline 25 s as well).
- **Log retention**: S2 job, 30 days by default; audit events are not part of it.
- **Host process list**: execution commands are visible in the runner host's process list.
- **Rate limit granularity**: 120 MCP calls per minute and, since S2, 30 executions per user per minute; not per execution cost.
- **Kernel sharing**: rootless containers on one host share its kernel; a kernel escape reaches the runner account and
  its engine. Hence one owner per host.
- **Client confirmation and vision**: how ChatGPT Plus confirms write tools and whether its model sees tool images are `unverified`;
  see [AI-CODING-MCP-COMPATIBILITY.md](AI-CODING-MCP-COMPATIBILITY.md).

## Security acceptance requirements (S2-S4)

### S2: multi-user runner platform (`implemented (S2)`, see the [S2 report](AI-CODING-S2-REPORT.md))
- [x] ~~Numbered migration~~: rejected, it would break the image-switch rollback; the schema stays idempotent and flag-gated.
- [x] Container tests on an isolated Linux environment: separate rootless engines of dedicated users on the Linux host.
- [x] Rootless Linux Docker enforcement and isolation tests (on the acceptance host; not in CI, there is none).
- [x] Removed repository permission and a runner no longer allowed stop an existing workspace (tested); disabled
  account handled by the same round (implemented, not separately tested).
- [x] Running executions cancelled when access is withdrawn.
- [x] Retention job for executions, logs, ended workspaces and enrollment tokens.
- [x] Hub signing key rotation without re-enrolling, and runner key rotation (documented and tested).
- [ ] Multi-instance gateway and immediate cross-node revoke (single instance only).
- [x] Final review: start/destroy and connect/revoke races closed, exact execution rate, stricter container check,
  runner over HTTPS with certificate validation, both intermittent test failures explained and fixed.

### S3: repository workspaces and controlled egress (`implemented (S3)`, see the [S3 report](AI-CODING-S3-REPORT.md))
- [x] Commit, branch and PR credentials stay on the server: files are written into the sandbox by the server through the runner protocol; nothing is mounted or injected.
- [x] Path rules, protected paths and branches, secret scan and the expected parent apply to workspace commits (same function as the commit API; tested).
- [ ] ~~Quota-enforced volume~~: not done; `/workspace` is an `exec,nosuid,nodev` tmpfs, so compiled binaries run, counted against memory.
- [x] Python helper replaced by a static `O_NOFOLLOW` helper in the approved images (Python, Node.js, Rust, PHP).
- [x] Explicit registry allowlist, decided by the runner per connection: names only, port 443, public and non-local addresses, one resolution, TLS server name equal to the host, byte budget; private IPs, metadata, rebinding, redirects and bypass attempts tested.
- [x] ~~Persist recent job IDs across runner restarts~~: done in S2.
- [ ] Execution-cost limits (S2 has a per-user count per minute) and multi-instance gateway revocation propagation.

### S3.1: native agent (`implemented (S3.1)`, see the [S3.1 report](AI-CODING-S3.1-REPORT.md))

Native execution is a trusted mode, not a sandbox ([NATIVE-AGENT.md](NATIVE-AGENT.md#native-execution-is-not-a-sandbox)):
a command has every permission of the device's OS account. The controls are authorization and visibility, not isolation:

- Off twice by default: `FULLREPO_RUNNERS_NATIVE_ENABLED` on the server, and per project on the device (`--allow-exec`,
  `--allow-pty`; file writes can be turned off with `--read-only`). The server checks the project's permissions before it
  starts a command; the device checks them again before it runs one.
- A device belongs to one user (enrolled through SSO, by a person, not an AI); a project is reachable only through the
  repository its owner shared it for, and only while that user may push there (the S2 supervisor round applies).
- File tools stay inside the shared directory without following links; commands do not and are not claimed to.
- No OS restriction is enforced or reported as enforced (`restriction:none`). Commands get a minimal environment; no
  administrator rights, Docker group membership or credentials are granted by FullRepo.
- Terminal input is audited by size only; logs and output ranges pass the server's credential redaction.
- Local termination (`fr agent end-sessions`, `unshare`, `stop`) and revocation work without the server's help.
- Residual risk: a compromised FullRepo server, owner account or AI token with access to a project with `exec` can run
  anything the device account can. Use a dedicated OS account, VM or development server without production access.

### S4: browser verification and hardened isolation (branch, acceptance pending)
- [x] Browser in native sessions: opt-in per project, own profile per project, navigation limited to loopback and listed
  origins, redaction, bounded answers, closed with the session (tested on macOS).
- [x] Text evidence next to pictures (aria snapshot, layout, console, network).
- [ ] Browser for sandbox workspaces (not built).
- [ ] Confirm `readOnlyHint` and `destructiveHint` prompts on each supported conversational client.
- [ ] Gate any future shared runner support on VM or microVM isolation (gVisor, Kata, or Firecracker).
