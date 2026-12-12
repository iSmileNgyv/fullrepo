# AI Coding: S2 report

Date: 2026-12-12. Scope: multi-user runner infrastructure on top of the S0 runner protocol.

**S2 is closed (2026-12-12): accepted within its documented single-server, single-owner runner trust model.** It
is merged into `main` and pushed, and **not deployed**: runner functionality stays off everywhere
(`FULLREPO_RUNNERS_ENABLED=false` is the default, and production has no runner variable). The
[final review](#final-review-2026-12-12) fixed six defects, explained both intermittent test failures, isolated the
test network and added the HTTPS acceptance. The [closing summary](#closing-summary) lists the final results and the
limitations that S2 keeps.

## Closing summary

Final acceptance results (code `dd72e81`, report `60e23a8`, on a separate Linux environment with rootless engines of
two OS users; [details](#final-review-2026-12-12)):

| Check | Result |
| --- | --- |
| Whole Rust workspace, non-ignored | 576 passed; the one failure is the load-sensitive `postgres` timing test (below) |
| REST contract suite (S0/S1), runners off | 234 passed; no runner tables created |
| Container suite, two OS users, HTTPS | 6, 1 and 1 passed; 3 of 3 repeats each |
| Intermittent failures | Both explained (test defects) and fixed; 30 of 30 repeats passed |
| Rollback S2 → S1 → S2 | S1 passed the contract suite on the S2 database; S2 started again |
| Test resources | Removed; host lists identical before and after |

Limitations kept (not fixed in S2, carried forward):

- **Load-sensitive performance test**: `postgres::full_twenty_thousand_file_snapshots_and_missing_negotiation` asserts
  < 2 s for a 20,000-file push on a debug build and fails on a busy host; it was not weakened. It needs a quiet
  machine or CI.
- Single server instance; no multi-instance routing or immediate cross-node revoke.
- One owner per runner host, enforced by operation; containers share the host kernel.
- No CI for container, acceptance and HTTPS tests; Podman and other distributions untested.
- Withdrawal latency up to one supervisor round (about 5 s); pattern-based redaction.
- MCP `2026-07-28`, audit UI page and the `SandboxProvider` trait not done.
- `noexec` in-memory workspace and network `none` only: addressed in S3.

## Status

| Item | State |
| --- | --- |
| S1 | Closed 2026-12-12 with the owner's ChatGPT Plus production acceptance ([S1 report](AI-CODING-S1-REPORT.md#production-acceptance-result)); `37c5b92`, merge `6b0c76d`, pushed to `origin/main` (fast-forward `876df59..6b0c76d`, no force) |
| S2 code | Merged into `main` (fast-forward) and pushed to `origin/main`, no force; commits [below](#commits-and-changed-files) |
| Automated tests | Pass after the [final review](#final-review-2026-12-12): first run, reruns and repeats reported separately |
| Real Linux acceptance | Passed twice on a separate Linux environment with two rootless engines of two OS users ([first](#real-linux-acceptance), [final review](#final-review-2026-12-12)), including HTTPS with certificate validation |
| Test resources | All removed after each of the two acceptance environments; containers, volumes, networks, images and running services identical before and after both |
| Production | Unchanged: S2 not deployed, runners off |
| Production disk | Was 96 % at its worst, growing about 23 GB a day through one container log. On the owner's instruction that log was emptied: **47 %** now; it still has no rotation ([details](#production-disk)) |

## Final review (2026-12-12)

Review of `feat/s2-runners` before accepting S2: runner authentication, enrollment, key rotation and revocation; job
signing, ownership, replay protection, leasing and cancellation; races around disconnect, restart and withdrawal;
container isolation and its verification; limits, cleanup and redaction; migration strategy, schema setup, crash
recovery and rollback; feature-off behaviour and S0/S1 regressions. Reviewed code: `src/runners.rs`,
`src/runners/workspaces.rs`, `src/runners/schema.sql`, the runner's `agent.rs`, `identity.rs`, `sandbox.rs`, and the tests.

### Defects found and fixed

| # | Defect | Effect | Fix |
| --- | --- | --- | --- |
| 1 | `start_execution` checked that the workspace was `ready`, then inserted the execution outside any lock | A destroy, access withdrawal or expiry between the two left a running command in a workspace being removed | Status re-checked under a row lock (`FOR SHARE`) in the transaction that inserts; destroy, withdrawal and expiry update that row and so wait for it (`cf1ad10`) |
| 2 | Access withdrawal cancelled the running execution first, then ended the workspace | A new execution could start in between | Workspace ended first, then its execution cancelled (`cf1ad10`) |
| 3 | The per-user execution rate was counted without a lock | Parallel calls could exceed it | Counted under the user's row lock in the inserting transaction (`cf1ad10`) |
| 4 | A runner revoked between authentication and the registration of its connection | Revocation found nothing to close; the connection lived until the next ping (15 s) | Checked again after registration, closed with `4401` (`cf1ad10`) |
| 5 | An expired workspace left its running execution to be reported as `lost` | Misleading state | Cancelled with the workspace (`cf1ad10`) |
| 6 | Container verification did not cover `/tmp` size, shared memory, OOM kill, sysctls and ulimits | An engine default could change them unnoticed | Verified too; refused otherwise (`cf1ad10`) |

Reviewed without finding a defect: enrollment (single use, transaction, SSO only), challenge signing, key rotation
across a lost `key.rotated` or a crash, hub key handover, owner and runner binding of jobs, persisted replay guard,
results only from the assigned runner and only once, lease and acceptance timeouts, log sequence and limits, redaction
points, retention, feature-off routing, schema setup (one transaction under an advisory lock).

### The intermittent test failures

The earlier "unexplained runner test failure" was reproduced and explained. Every run now writes to its own numbered
directory, so no log is overwritten. 30 runs of the unchanged code (`fe257b5`) on the acceptance host: **8 failed**,
from two causes (9 failures; [log](../deploy/s2-acceptance/evidence/final-review/01-reproduction-fe257b5.txt)), both in the
tests, not in the implementation:

| Test | Failures in 30 | Cause | Fix |
| --- | --- | --- | --- |
| `a_runner_replaces_its_key_and_the_old_key_stops_working` | 5 | After `ready` the server sends the reconciliation job from a task of its own, so it can arrive before the reply to `key.rotate`; the test's fake runner took the first message as the reply. The real runner handles messages in any order | The fake runner skips the reconciliation job (`683e793`) |
| `the_feature_is_off_by_default` | 4 (one run had both) | The test sent bodies with GET requests to routes that answer 404; the server closes such a connection after answering (the body was not read), the test client had pooled it, and the following request reused the closed connection: "Unexpected EOF" (3 times on a POST, which the client does not retry, once on a GET) | Bodies only where needed, `Connection: close` on these requests (`dd72e81`) |

After the fixes: **30 of 30** runs passed (see [repeats](#reruns-and-repeats)).

### Test environment isolation

The [port incident](#incident-during-the-run-fixed-ports) is now prevented by construction, not by choosing free ports:
every test process runs inside the network namespace of the test PostgreSQL container, which was created with
`--network none` and so has only a loopback interface. A test can reach PostgreSQL and the processes of its own run,
and nothing else on the host or beyond, whatever port it uses and whatever another service does with its ports. Each run
records a check before any test: the only interface is `lo`, and `1.1.1.1:443`, `8.8.8.8:53`, the host's own address
on port 22 and a port that is in use on the host's loopback (`127.0.0.1:3478`) are all unreachable. Each run also
runs in a systemd scope with 10 GB memory, 6 CPUs and 8192 tasks.

### HTTPS

The runner was run as OS user A against the test server behind TLS, with three certificates: one from a private test
CA for `127.0.0.1`, one from the same CA for `other.example`, and one from an unknown CA for `127.0.0.1`.

| Case | Enrollment (HTTPS) | Connection (WSS) |
| --- | --- | --- |
| Private CA, right name, CA in `SSL_CERT_FILE` | Enrolled | Connected; a job ran end to end |
| Unknown CA | Refused: `invalid peer certificate: UnknownIssuer` | Refused, never connected (no `runner.connect` event) |
| Right CA, wrong name | Refused: `certificate not valid for name "127.0.0.1"` | Refused, never connected |
| Private CA not trusted (system store only) | Refused: `UnknownIssuer` | (not reached) |

No refused attempt reached the server: the enrollment token stayed unused until the trusted attempt.

### First run of the complete suite

Evidence of the final review: [deploy/s2-acceptance/evidence/final-review](../deploy/s2-acceptance/evidence/final-review)
(one directory per run on the host, copied before teardown; summaries, isolation check, HTTPS, container and acceptance
output). Code `dd72e81`, built in `rust:1-bookworm`, run on the acceptance host in the isolated namespace; every step is the first
run of that build.

| Step | Result |
| --- | --- |
| Whole Rust workspace, non-ignored (57 binaries) | 576 passed, **1 failed**, 12 ignored. The failure: `backup` runs `pg_dump` inside the PostgreSQL container, which listened on port 55432 while the tools there used the default 5432: an error of the new environment, not of the code. Fixed in `setup.sh` (`PGPORT`); see the complete run below |
| REST contract suite (S0/S1), runners off | **234 passed**; database at migration 15 with 0 runner tables |
| Container suite on rootless engines | **6 passed** |
| Runner processes of two OS users | **1 passed** |
| Runner over HTTPS | **1 passed** |
| Rollback: S2 (runners on) creates its tables; then the S1 server (`6b0c76d`) starts on that database and passes the contract suite; then S2 starts again | S2: migration 15, 6 runner tables; S1 started and **234 passed**; S2 started again (`200`) |

### Complete run after the environment fix

The PostgreSQL test container recreated with `PGPORT=55432`, then every step again ([log](../deploy/s2-acceptance/evidence/final-review/04-complete-run-after-environment-fix.txt)):

| Step | Result |
| --- | --- |
| Whole Rust workspace, non-ignored (57 binaries) | 576 passed, **1 failed**, 12 ignored; `backup` passed. The failure: `postgres::full_twenty_thousand_file_snapshots_and_missing_negotiation`, the assertion that a push of 20,000 files takes < 2 s (< 3 s for the first) on a **debug** build, at a host load average of 24. It passed in the first run of the same build |
| REST contract suite, runners off | **234 passed**; migration 15, 0 runner tables |
| Container suite | **6 passed** |
| Runner processes of two OS users | **1 passed** |
| Runner over HTTPS | **1 passed** |
| Rollback (S2 → S1 → S2) | S1 **234 passed** on the S2 database; S2 started again (`200`) |

The `postgres` timing test, repeated at load average 24 ([log](../deploy/s2-acceptance/evidence/final-review/05-postgres-timing.txt)):
1 of 5 runs passed with the other tests of its binary, 2 of 5 alone. S2 does not change the push path (its only change
in that area is a new redaction function next to the secret patterns, used by the runner code alone), and the test passed
10/10 at load average 15 in the initial acceptance. It measures the host's load, not an S2 regression; it is not
weakened here.

### Reruns and repeats

| What | Runs | Result |
| --- | --- | --- |
| `workspaces` non-container tests (11), unchanged code `fe257b5` | 30 | 22 passed, **8 failed** (causes above) |
| `workspaces` non-container tests (13, with the new race and schema tests), `dd72e81` | 30 | **30 passed** |
| Runner unit tests | 20 | **20 passed** |
| Container suite (6 tests) | 3 | **3 passed** |
| Runner processes of two OS users | 3 | **3 passed** |
| Runner over HTTPS | 3 | **3 passed** |

New tests in this review: six starts at once with a rate of 3 (exactly 3 start, 3 get `execution_rate_limited`);
12 start/destroy races per run, never an execution left running in an ended workspace; eight schema setups at once;
the HTTPS acceptance.

### Differences from the approved S0 architecture

| S0 plan | S2 as built | Why |
| --- | --- | --- |
| Runner schema becomes numbered migration `0016` | Stays the idempotent, flag-gated `schema.sql`, applied in one transaction under an advisory lock | An older image refuses a database with an unknown migration: rollback would break. Verified: S1 runs on an S2 database |
| Multi-instance gateway routing and immediate cross-node revoke (S2) | Not done; single server instance | Open, see blockers |
| `SandboxProvider` trait (S2-S3) | Not done; one concrete Docker sandbox | Not needed for S2 |
| Audit UI page (S2) | Not done; audit events in the database and API only | |
| Podman tested (S2) | Not tested | |
| MCP `2026-07-28` (S2) | Not done | |
| Runner protocol v1 subset | Extended: `ready.hub_key`, `key.rotate`, `key.rotated`; the owner's UID in every signed job input | Key rotation without re-enrolling; owner binding. Optional for other runners (an AI Hub runner ignores them) |
| Replay window of 25 s after a runner restart | Accepted job IDs persisted before running | Closes the window |
| Running work continued after access was withdrawn | Ended within one supervisor round (5 s) | Requirement |
| Any number of runners per engine | One runner per engine unless `allow_shared_engine` | Owners never share an engine |
| Accepted = `job.accept` received | Also a ping or log naming the job; not accepted within 30 s = `failed` | A lost `job.accept` must not fail running work |
| No execution rate, no retention, raw logs | 30 per user per minute; 30-day retention; credential patterns redacted | Requirements |
| REST | New: `POST /api/runners/{id}/pause`, `/resume`, `PUT /api/runners/{id}/repositories`; workspace `network` field; runner list `connected`, `isolation`, `keyRotatedAt`, `pausedAt`, status `paused` | Lifecycle requirements |
| Runner `config.json` | New: `engine_host`, `allow_shared_engine`, `key_max_age_days`, `network`, `tenant_id` | |
| Runners enrolled before S2 | Have no `tenant_id`: the owner check is skipped for them | Compatibility; runners were never enabled in production, so none exist there |

### Remaining blockers and security limitations

Blockers for production use of runners (S2 is not deployed and runners stay off):

- **Single instance only**: connections and waiting calls live in one server process; with several instances, a revoke
  reaches a runner connected elsewhere only on its next ping (15 s), and calls fail if routed to another instance.
- **No CI**: container, acceptance and HTTPS tests run only by hand on a prepared Linux host.
- **Trust model enforced by operation**: one owner per host cannot be checked by FullRepo.
- **A load-sensitive performance test** (`postgres`, < 2 s for a 20,000-file push on a debug build) fails on a busy
  host; it needs a quiet machine or CI to be meaningful. Not related to S2.

Security limitations:

- Containers share the host kernel; a kernel escape reaches the runner account and its engine.
- Withdrawal takes up to one supervisor round (about 5 s); a revoked ordinary personal token is not tracked per workspace.
- Redaction is pattern-based; custom formats and secrets split across log chunks pass.
- Runner owners see and can forge everything on their runner (by design).
- A CA trusted by the runner host can issue a certificate for the server's name.
- `noexec` in-memory workspace, network `none` only (S3).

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

## Initial test results (2026-12-11/12, before the final review)

Superseded by the [final review](#final-review-2026-12-12); kept as the record of the first acceptance.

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

The intermittent `workspaces` failure was explained in the [final review](#the-intermittent-test-failures): two test defects.

## Real Linux acceptance

The first acceptance run (2026-12-11/12). The final review ran it again on a new environment with the same layout
(`frs2-20261212-1626`), with the PostgreSQL container in its own network namespace (`--network none`) and every test
inside that namespace.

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

Read-only inspection on 2026-12-11/12 (`df`, `du`, `docker system df`).

**Update 2026-12-12:** the owner said the cause of the log growth is known and is not part of this work, and asked to
delete the log. It was emptied in place (`truncate -s 0` on the container's json-file log, 193.67 GB); the container kept
running (same start time) and keeps logging. Disk use went from **94 % to 47 %** (206 GB free). Nothing else was deleted
or changed. The log still has no rotation, so it grows again at the same rate until its owner adds one (option 1 below).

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

- **Production disk** (above): the AI Hub container log was emptied on the owner's instruction, but without rotation it
  grows again by about 23 GB a day; outside FullRepo, owner action needed.
- **Kernel sharing**: rootless containers on one host share its kernel; a kernel escape reaches the runner account
  and its engine. Hence one owner per host, which FullRepo cannot verify.
- **Single instance**: runner connections live in one server process; multi-instance routing and immediate
  cross-node revoke are not done (other instances learn on the next 15 s ping).
- **Withdrawal latency**: up to one supervisor round (about 5 s). A revoked ordinary personal token is not tracked per
  workspace (task tokens are). The disabled-account path uses the same round but was not tested separately.
- **Redaction** is pattern-based: custom formats and secrets split across two log chunks are not caught.
- **`noexec` in-memory workspace**: compiled binaries cannot run; contents are lost on restart (S3).
- **Network**: only `none`; no egress policy (S3).
- **Not tested**: Podman, other distributions, Docker Desktop on Linux; the host memory reserve. (HTTPS with a private CA
  and certificate rejection: tested in the final review.)
- **Load-sensitive test**: the timing assertion in `postgres` (< 2 s on a debug build) can fail on a loaded host; it
  passed in the final review. (The intermittent `workspaces` failures: explained and fixed in the final review.)
- **MCP `2026-07-28`** (`server/discover`, `resultType`, `ttlMs`/`cacheScope`), planned for S2 in S0, is not done.
- **No CI**: all container and acceptance tests are run by hand on a prepared host (`deploy/s2-acceptance`).
- **Rollback**: S2 schema changes are additive `ALTER … IF NOT EXISTS`; the S1 server ran on a database prepared by S2
  with runners on and passed the contract suite (final review). Not exercised on a real deployment, since S2 was not
  deployed.

## Documentation

- [RUNNERS.md](RUNNERS.md) (new): trust model, workspace restrictions, rootless install, enrollment, policy, operation,
  runner and hub key rotation, server configuration, job lifecycle.
- [AI-CODING-THREAT-MODEL.md](AI-CODING-THREAT-MODEL.md): S2 trust model, threat table, credential lifecycle, residual
  risks, S2 checklist.
- [deploy/s2-acceptance](../deploy/s2-acceptance): environment setup, build, test driver, teardown, evidence.

## Commits and changed files

Branch `feat/s2-runners`, based on `6b0c76d` (S1 closure on `main`); merged into `main` as a fast-forward and pushed on 2026-12-12.

| Commit | Content |
| --- | --- |
| `7b0d4af` | Runner key rotation, hub key handover, owner binding, persisted replay guard, container verification, one engine per runner, pause and repository changes, acceptance timeout, access withdrawal, network policy, execution rate, secret redaction, retention |
| `650ebba` | Linux acceptance test with runner processes of two OS users, acceptance environment scripts, runner documentation |
| `bb2441a` | A job the runner reports in pings or logs counts as accepted |
| `93b0135` | Build needs libdbus for the CLI keyring; threat model update; test driver |
| `7c9f606` | Acceptance: show the whole refusal; test-only rebuild |
| `156eb9a` | Contract run on free ports, teardown, evidence, documentation corrections |
| `fe257b5` | First S2 report, plan status |
| `cf1ad10` | Final review: start/destroy and connect/revoke races, exact execution rate, expiry cancels, stricter container check, HTTPS acceptance test, isolated test network, rollback check |
| `683e793` | Final review: key rotation test independent of message order (first intermittent failure) |
| `dd72e81` | Final review: no connection reuse after a 404 in the feature-off test (second intermittent failure); repeat support |
| `60e23a8` | `PGPORT` in the test environment, evidence of the final review, report, plan, threat model, runner documentation |
| the commit with this version of the report | S2 closed: closing summary, merge and push state |

Changed files (`git diff --stat 6b0c76d`):

- `cli/Cargo.lock`
- `cli/crates/fullrepo-runner/Cargo.toml`, `src/agent.rs`, `src/identity.rs`, `src/main.rs`, `src/protocol.rs`, `src/sandbox.rs`
- `cli/crates/fullrepo-server/src/config.rs`, `src/rules.rs`, `src/runners.rs`, `src/runners/schema.sql`,
  `src/runners/workspaces.rs`, `tests/workspaces.rs`
- `cli/crates/fullrepo-server/Cargo.toml` (test-only `tokio-rustls`, `rustls-pemfile`)
- `deploy/s2-acceptance/setup.sh`, `build.sh`, `rebuild-tests.sh`, `run-tests.sh`, `teardown.sh`, `evidence/*`,
  `evidence/final-review/*`
- `docs/RUNNERS.md`, `docs/AI-CODING-THREAT-MODEL.md`, `docs/AI-CODING-PLAN.md`, `docs/AI-CODING-S2-REPORT.md`
