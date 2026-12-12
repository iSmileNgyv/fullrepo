# AI Coding: S2 report

Date: 2026-12-12. Scope: multi-user runner infrastructure on top of the S0 runner protocol.

**S2 is implemented and accepted on a real Linux host. It is not deployed**, not merged into `main` and not pushed: it
is on the local branch `feat/s2-runners`. Runner functionality stays off everywhere (`FULLREPO_RUNNERS_ENABLED=false` is
the default, and production has no runner variable). S3 is not started.

## Status

| Item | State |
| --- | --- |
| S1 | Closed 2026-12-12 with the owner's ChatGPT Plus production acceptance ([S1 report](AI-CODING-S1-REPORT.md#production-acceptance-result)); `37c5b92`, merge `6b0c76d`, pushed to `origin/main` (fast-forward `876df59..6b0c76d`, no force) |
| S2 code | `feat/s2-runners`, commits [below](#commits-and-changed-files); local only |
| Automated tests | Pass ([results](#test-results)) |
| Real Linux acceptance | Passed on a separate Linux environment with two rootless engines of two OS users ([acceptance](#real-linux-acceptance)) |
| Test resources | All removed; containers, volumes, networks, images and running services identical before and after |
| Production | Unchanged: S2 not deployed, runners off |
| Production disk | **96 % at its worst during this work and growing about 23 GB a day**: [findings and options](#production-disk). Nothing was deleted |

## Before implementation

- **S1 closed**: the [S1 report](AI-CODING-S1-REPORT.md) records the production acceptance results (branch creation,
  targeted editing, atomic commits, optimistic concurrency, PR creation, protected branches, read-only paths, secret
  scanning, blocked paths, atomic rejection, overlapping edit detection: all passed) with the limitations kept:
  Python tests were not executed, approval enforcement was verified through merge checks, runtime execution remains disabled.
- **Unpushed commits**: `main` was ahead of `origin/main` with the S0/S1 history only; it was pushed as a fast-forward
  (`876df59..6b0c76d`). No force push, no unrelated changes (the untracked `.fullrepo*` files in the working tree were not
  included).
- **S0 review** (architecture, threat model, runner protocol, MCP/AI Hub compatibility documents in this repository).
  Gaps that S2 had to close: a replay window after a runner restart (in-memory job IDs only), no key rotation, the
  owner not bound into signed jobs, nothing verifying that the engine actually applied the container restrictions, two
  runners able to share one engine, running work not stopped when access was withdrawn, no retention, no execution rate
  limit, raw command output stored. The protocol was extended, not replaced; no new service, no separate repository.

## Implementation

| Requirement | Implementation |
| --- | --- |
| User-owned registration, enrollment, authentication | S0 enrollment (SSO only, push on each repository, 15 min, single use) and Ed25519 challenge; runner IDs validated before lookup; failures audited (`runner.auth`); the owner's UID stored on the runner (`tenant_id`) |
| Credential rotation | Runner key: `key.rotate` with proof of possession, offered key promoted on its first sign-in, old key `4401` afterwards, crash-safe (`identity.key.next`); by request (`fullrepo-runner rotate-key`) or after `key_max_age_days` (30). Hub key: `ready` carries the new public key endorsed by the previous one (`FULLREPO_RUNNERS_PREVIOUS_SIGNING_KEY`) |
| Revocation | S0 `DELETE /api/runners/{id}` (`4401`, sandboxes removed, restart refused), plus pause/resume and changing the allowed repositories |
| Outbound only | Unchanged: the runner opens a WSS connection; HTTPS required except loopback; system CA store and `SSL_CERT_FILE` now trusted (private CA) |
| Heartbeat, capabilities, lifecycle | Ping every 15 s; capabilities now include the measured isolation (`engine:rootless`, `runtime:runc`, `cgroup:2`, `network:none`); runner list shows `online`/`offline`/`paused`/`unsupported`, `connected`, `isolation`, `keyRotatedAt` |
| Ownership and repository authorization | Server on every request; the owner's UID is part of every signed job's input and the runner refuses another owner (`wrong_owner`); a supervisor round every 5 s ends work whose owner is disabled, lost push permission or task token, or whose runner is no longer allowed (`workspace.withdrawn`) |
| Dispatch, leasing, ack, cancellation, timeout, recovery | S0 assign/lease/ack/cancel; new: an execution not accepted within 30 s fails without running; pings and logs count as acceptance; executions are never repeated (`lost`) |
| Isolated execution, limits | One container per workspace, `--network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges --user=10001:10001`, memory = swap, CPU, PIDs, ulimits, tmpfs size; **every container is read back with `docker inspect` and removed if any restriction differs** (`isolation_failed`) |
| No host/socket/privileged/cross-workspace access | No mounts, devices, host namespaces or engine socket (verified by inspect and in the sandbox); one engine per runner (`check_engine` refuses an engine with another runner's sandboxes); state directory must be `0700`, key `0600` |
| Network policy | Explicit `network` field on workspaces; only `none` is accepted (`network_policy_unsupported` otherwise); the runner refuses another policy. Egress allowlists are S3 |
| Audit, bounded output, redaction, cleanup | Audit events for connect, auth failure, key rotation, withdrawal; 1 MiB per execution; built-in credential patterns replaced by `[REDACTED]` in logs, errors and the stored command; retention job (30 days) for ended workspaces, executions, logs and enrollment tokens |
| Replay, duplicates, expired leases, unauthorized completion | Accepted job IDs persisted on disk before running (`seen-jobs.json`); results only from the assigned runner, once, while running |
| Rate limits | 30 executions per user per minute (`execution_rate_limited`; a true idempotent repeat is exempt) |
| Feature flag | Off by default; off means no routes, tables, tools or background work (tested again) |

### Decisions

- **Supported trust model**: a runner serves exactly one owner; one engine per runner; a container is **not** treated as
  a boundary between mutually untrusted people, so different owners need different hosts or VMs. Shared runners stay
  unsupported until microVM/gVisor isolation. Enforced where FullRepo can (owner binding, engine check, inspect
  verification) and documented where it cannot ([RUNNERS.md](RUNNERS.md#supported-trust-model)).
- **No numbered migration `0016`** (planned in S0, rejected): `sqlx` refuses to start an older binary against a
  database with an unknown applied migration, which would break the image-switch rollback. The runner schema stays
  idempotent and created only when the feature is on.
- **Rootless engines** are the supported Linux setup; rootful needs `allow_rootful_engine`.

## Test results

Local (macOS): runner unit tests 11 passed; `cargo clippy -D warnings` and `cargo fmt --check` clean.

Linux acceptance host (Ubuntu 24.04, kernel 6.8, Docker 29.1.3; tests built in a `rust:1-bookworm` container):

| Suite | Result | Evidence |
| --- | --- | --- |
| Whole Rust workspace, non-ignored (57 test binaries, `--test-threads=4`) | First run: 497 passed, 78 failed, 11 ignored. 76 of the failures: 8 CLI binaries without `CARGO_BIN_EXE_fullrepo` (test driver error); rerun with it: **76 passed**. 1: `postgres::full_twenty_thousand_file_snapshots_and_missing_negotiation` asserts < 2 s on a debug build at load average 15; rerun **10/10 passed**. 1: one non-container test of `workspaces` (the log was overwritten before it was read, so which one is unknown); reruns **11/11 passed four times** | [first run](../deploy/s2-acceptance/evidence/workspace-first-run.txt), [CLI rerun](../deploy/s2-acceptance/evidence/cli-rerun.txt), [postgres](../deploy/s2-acceptance/evidence/postgres-rerun.txt), [repeats](../deploy/s2-acceptance/evidence/workspaces-repeat-1.txt) |
| REST contract suite (S0/S1 regression, real server and database, runners off) | **234 passed**, 0 failed; database at migration 15 with 0 runner tables | [contract](../deploy/s2-acceptance/evidence/contract.txt) |
| Container suite on rootless engines (`--ignored`) | **6 passed** (227 s), including the S0 suites `failing_tests_are_fixed_through_mcp`, `another_user_gets_nothing_even_with_full_repository_rights`, `the_sandbox_holds`, `a_killed_runner_process_recovers_and_expired_workspaces_are_removed` and the S2 suites below | [containers](../deploy/s2-acceptance/evidence/containers.txt) |
| Real-process acceptance with two OS users | **1 passed** (37.9 s) | [acceptance](../deploy/s2-acceptance/evidence/acceptance-os-users.txt) |

New non-container tests (all passing): key replacement and old key `4401`; hub key handover by the previous key; only
the owner pauses a runner or changes its repositories; unaccepted executions fail and withdrawn access ends running
work; execution rate limit and retention.

The one unexplained intermittent `workspaces` failure is listed under [risks](#unresolved-risks-and-limitations).

## Real Linux acceptance

**Environment.** The Linux server that runs the production projects, with a separate environment created only for
this run (no Docker Desktop): two new unprivileged OS users with their own subordinate UID ranges, each with its own
**rootless Docker engine** as a user systemd service (rootlesskit 1.1.1, slirp4netns, cgroup v2 with delegated
`cpu memory pids`, runc); a tmpfs PostgreSQL container on `127.0.0.1` with a memory limit; a build container (`--rm`);
all with the unique prefix `frs2-20261212-a969`. Before the run, the host's containers (64), volumes (40), networks (36),
images (127) and running services (30) were recorded.

| Check | Result |
| --- | --- |
| Enrollment and authenticated connection | Valid token enrolled both OS users' runners; invalid, expired and reused tokens `401` |
| Two independent users, separate runners and workspaces | Each user's runner on its own engine; state directories `drwx------` per user |
| Cross-user rejection | User B gets `workspace_not_found`/`execution_not_found` for every tool on A's objects, an empty runner list, `permission_denied` naming A's repository; a second runner on A's engine refused; on the host, B gets "Permission denied" on A's key and on A's engine socket |
| Invalid/expired/revoked credentials | Enrollment as above; old runner key after rotation `4401`; revoked runner: process exits 1, sandbox removed, restart refused |
| Job lifecycle and cancellation | Run, logs, result; cancellation kills every process of the workspace |
| Disconnect and recovery | Runner process `SIGKILL`ed during a command: execution `lost`, not repeated; runner back, files kept, orphaned command stopped |
| Resource limits | Memory: exit 137; processes: "Cannot fork" at the cap, fork bomb stopped; disk: "No space left"; timeout kills a command ignoring `TERM`; logs truncated at the cap; cgroup read inside: `cpu.max 100000 100000`, `pids.max 64`, memory 268435456, swap 0 |
| Host and workspace isolation | Workspace PID 1 runs as host UID 1000010000 (subordinate range, not root, not the runner user); uid 10001, `CapEff 0`, `NoNewPrivs 1`, seccomp 2; read-only root; no host paths, no Docker socket; only `lo`; network unreachable, DNS fails; `/workspace` is `noexec` |
| Engine isolation reported | `fullrepo-runner check`: `{"cgroup":"2","engine":"rootless","network":"none","runtime":"runc"}` |
| Cleanup after success and failure | No sandbox left on either engine after the tests, including the killed-runner and revoked-runner cases; expired workspace removed by TTL |
| Feature disabled | Enrollment `404` through the API and through the runner binary |
| S0/S1 regressions | Contract and workspace suites above |

**Teardown** (`deploy/s2-acceptance/teardown.sh`): sandboxes removed through each user's engine, engines stopped,
linger disabled, users deleted (no entry left in `passwd`, `group`, `subuid`, `subgid`, linger), PostgreSQL and build
containers removed, working directory and scripts removed. Afterwards the lists of containers, volumes, networks, images
and running services were **identical** to the ones recorded before. No existing container, volume, database, service
or network was stopped, restarted, changed or removed.

### Incident during the run: fixed ports

The first contract run started the test server and the fixture identity provider on fixed ports `18181`/`18182`. Both
were already published on `127.0.0.1` by containers of other projects on that host. Our processes failed to bind and
the contract tests sent their HTTP requests to that other service, which answered `302` to all of them; all tests
failed. The requests were the tests' own fixture calls (repository, branch, commit, pull request creation as a
test user); the redirects suggest they reached a login front and created nothing, but that service was not inspected
(outside FullRepo's scope). Its owner may see these requests in its access log around 2026-12-11 23:15–23:45 UTC. Fixed:
ports are chosen by the kernel and checked free, the server and identity provider must answer before any test runs
(`156eb9a`).

## Production disk

Read-only inspection on 2026-12-11/12 (`df`, `du`, `docker system df`); **nothing was deleted or changed**.

| Item | Size | Note |
| --- | --- | --- |
| Root filesystem | 387 GB, **91 % → 96 %** during the day, 94 % after our test environment was removed (26 GB free) | |
| `/var/lib/docker/containers` | 175 GB+ | Almost all of it one file |
| json-file log of container `iso-aihub-api-1` (AI Hub) | 183.9 GB at 2026-12-11 21:20 UTC, **193.3 GB at 2026-12-12 07:18 UTC** | **+0.95 GB/h (about 23 GB/day)**; no `max-size`, no `/etc/docker/daemon.json`. At this rate the disk is full in about a day |
| Docker build cache | 36.1 GB | 35.3 GB reclaimable |
| Docker images | 80.7 GB | 63.0 GB not used by a container, including rollback images (`fullrepo:prev`, `pre-ed24115`, `010c3e4`) and other projects' |
| Dangling image | 0.9 GB | |
| systemd journal | 3.9 GB | |
| `/var/log` | 4.6 GB | journal included |
| restic cache (`/root/.cache/restic`) | 11 GB | |
| `/srv/fullrepo/backups` | 0.6 GB | Kept |
| Exited containers | many, of other projects | Owners' decision |

Safe options, most effective first (none executed; each needs the owner's go-ahead):

1. **Stop the log growth** (urgent). Give `iso-aihub-api-1` log rotation, e.g. `logging: {driver: json-file, options:
   {max-size: "100m", max-file: "3"}}` in its compose file, applied when its owner next recreates it. A global
   `/etc/docker/daemon.json` default only affects new containers and needs a Docker restart: not recommended now.
   Why that service writes about 1 GB/h is for its owner to look at.
2. **Reclaim that log** (about 193 GB): keep a tail if needed (`tail -c 1G <log> > /somewhere`), then
   `truncate -s 0 /var/lib/docker/containers/<id>/<id>-json.log`. The container keeps running; old log lines are lost.
3. `docker builder prune` (about 35 GB): build cache only; the next builds are slower.
4. `docker image prune` (dangling only, about 0.9 GB).
5. `journalctl --vacuum-size=1G` (about 2.9 GB).
6. `restic cache --cleanup` (only stale caches; the active one is rebuilt on demand).
7. Unused images (up to 63 GB): only selectively with their owners; **keep FullRepo's rollback images**.

## Unresolved risks and limitations

- **Production disk** (above): the AI Hub log fills the disk in about a day; outside FullRepo, owner action needed.
- **Kernel sharing**: rootless containers on one host share its kernel; a kernel escape reaches the runner account
  and its engine. Hence one owner per host, which FullRepo cannot verify.
- **Single instance**: runner connections live in one server process; multi-instance routing and immediate
  cross-node revoke are not done (other instances learn on the next 15 s ping).
- **Withdrawal latency**: up to one supervisor round (about 5 s). A revoked ordinary personal token is not tracked per
  workspace (task tokens are). The disabled-account path uses the same round but was not tested separately.
- **Redaction** is pattern-based: custom formats and secrets split across two log chunks are not caught.
- **`noexec` in-memory workspace**: compiled binaries cannot run; contents are lost on restart (S3).
- **Network**: only `none`; no egress policy (S3).
- **Not tested**: Podman, other distributions, Docker Desktop on Linux; the runner over real HTTPS with a private CA
  (the acceptance used loopback WebSocket; native CA support was added but not exercised); the host memory reserve.
- **Intermittent test**: one non-container `workspaces` test failed once on the loaded host and passed in four reruns;
  which test is unknown. Timing assertion in `postgres` is sensitive to host load.
- **MCP `2026-07-28`** (`server/discover`, `resultType`, `ttlMs`/`cacheScope`), planned for S2 in S0, is not done.
- **No CI**: all container and acceptance tests are run by hand on a prepared host (`deploy/s2-acceptance`).
- **Rollback images** and S2 compatibility: S2 schema changes are additive `ALTER … IF NOT EXISTS`; an S1 image runs
  against an S2 database (tables unused) but this was not exercised on a real deployment, since S2 was not deployed.

## Documentation

- [RUNNERS.md](RUNNERS.md) (new): trust model, workspace restrictions, rootless install, enrollment, policy, operation,
  runner and hub key rotation, server configuration, job lifecycle.
- [AI-CODING-THREAT-MODEL.md](AI-CODING-THREAT-MODEL.md): S2 trust model, threat table, credential lifecycle, residual
  risks, S2 checklist.
- [deploy/s2-acceptance](../deploy/s2-acceptance): environment setup, build, test driver, teardown, evidence.

## Commits and changed files

Branch `feat/s2-runners`, based on `6b0c76d` (S1 closure on `main`); not merged, not pushed.

| Commit | Content |
| --- | --- |
| `7b0d4af` | Runner key rotation, hub key handover, owner binding, persisted replay guard, container verification, one engine per runner, pause and repository changes, acceptance timeout, access withdrawal, network policy, execution rate, secret redaction, retention |
| `650ebba` | Linux acceptance test with runner processes of two OS users, acceptance environment scripts, runner documentation |
| `bb2441a` | A job the runner reports in pings or logs counts as accepted |
| `93b0135` | Build needs libdbus for the CLI keyring; threat model update; test driver |
| `7c9f606` | Acceptance: show the whole refusal; test-only rebuild |
| `156eb9a` | Contract run on free ports, teardown, evidence, documentation corrections |
| this report | `AI-CODING-S2-REPORT.md`, plan status |

Changed files (`git diff --stat 6b0c76d`):

- `cli/Cargo.lock`
- `cli/crates/fullrepo-runner/Cargo.toml`, `src/agent.rs`, `src/identity.rs`, `src/main.rs`, `src/protocol.rs`, `src/sandbox.rs`
- `cli/crates/fullrepo-server/src/config.rs`, `src/rules.rs`, `src/runners.rs`, `src/runners/schema.sql`,
  `src/runners/workspaces.rs`, `tests/workspaces.rs`
- `deploy/s2-acceptance/setup.sh`, `build.sh`, `rebuild-tests.sh`, `run-tests.sh`, `teardown.sh`, `evidence/*`
- `docs/RUNNERS.md`, `docs/AI-CODING-THREAT-MODEL.md`, `docs/AI-CODING-PLAN.md`, `docs/AI-CODING-S2-REPORT.md`
