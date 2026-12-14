# Runners: installation, enrollment and operation

Status: S3, **experimental and off by default**. Not deployed to production. See the
[S2 report](AI-CODING-S2-REPORT.md) and the [S3 report](AI-CODING-S3-REPORT.md) for what was verified and what was not.

A runner is a process on a machine of its owner. It connects **outbound** to FullRepo over HTTPS (a WebSocket on
`/runner/v1`), receives signed jobs, and runs them in locked-down containers of a container engine on that machine.
FullRepo never connects to a runner: no inbound port, no SSH.

S3.1 adds a second backend on the same protocol: **native runners**, the user's own machine through `fr agent`, which
work on shared directories without a sandbox. They are described in [NATIVE-AGENT.md](NATIVE-AGENT.md); this document is
about sandbox runners.

## Supported trust model

| Rule | Enforced by |
| --- | --- |
| A runner belongs to exactly one FullRepo user, who enrolled it. Nobody else can schedule work on it; platform admins get no bypass | Server (every request); runner (the owner's UID is part of every signed job, a job for another owner is refused) |
| A runner runs code only of the repositories its owner named, and only while the owner may push there | Server (every request and a supervisor round every 5 s that ends work whose access was withdrawn) |
| One engine, one runner identity. Two runners, and therefore two owners, never share a container engine | Runner (`check_engine` refuses an engine with another runner's sandboxes unless `allow_shared_engine`) |
| A container is **not** a boundary between mutually untrusted people. Different owners must not share a host: give each its own machine or VM | Documentation and operation: FullRepo cannot see the host. Shared or team runners stay unsupported until microVM or gVisor isolation (plan, S4 and later) |
| The runner host trusts FullRepo's signed jobs only inside the sandbox; the runner never runs anything on the host itself | Runner: no host execution path exists; every job is a sandbox operation |
| The runner owner sees everything that runs on their runner and can forge its results | Accepted: the owner's own code and results |

Rootless engines are the supported setup. A rootful engine directly on the host is refused unless the owner sets
`allow_rootful_engine` (Docker Desktop counts as separated, it runs in a VM).

## What a workspace is

Every workspace is one container, created with:

`--network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges --user=10001:10001 --pull=never`, memory with
swap equal to memory, CPU quota, PID limit, `nofile` and `core` ulimits, a size-limited `tmpfs` `/workspace` and `/tmp`
(in memory, counted towards the memory limit, `exec,nosuid,nodev`: compiled programs and build scripts run, set-user-ID
bits and device files have no effect); no bind mounts, volumes, devices, host namespaces or engine socket. Executing
compiled code gives a workspace nothing it did not have with an interpreter: the boundary is the user, the dropped
capabilities, the seccomp filter, `no-new-privileges` and the limits, all unchanged.

Workspace state (files in `/workspace`, caches in `/tmp`, `HOME=/tmp`) lives as long as the container: across executions
and runner restarts, not across a reboot of the runner host or a TTL expiry.

After creating it, the runner reads the container back from the engine (`docker inspect`) and compares every one of these
restrictions with what the engine actually applied, and also that the OOM killer is on, no kernel parameter (`sysctl`)
is set, and the `/tmp`, shared memory and `ulimit` values are the ones requested. A difference (a daemon default, a plugin, another runtime) removes
the container before any work reaches it and answers `isolation_failed`.

Files go in and out through `fullrepo-helper`, a static binary inside the image (`/opt/fullrepo/bin`, on the read-only
root), run with `docker exec` as the workspace's own user. It opens every path component with `O_NOFOLLOW` relative to the
directory before it, so no operation passes a symbolic link; it also starts commands (the working directory reached the
same way, environment values on its standard input, never on a host command line) and carries the egress bridge (below).
Nothing of the host is ever mounted.

## Approved sandbox images

A profile is an image with the helper. Build them on the runner's own engine; the runner never pulls and refuses an image
without `fullrepo-helper/1` (`image_unsupported`):

```sh
deploy/sandbox-images/build.sh        # fullrepo-sandbox-{python,node,rust,php}:1
```

| Profile | Base | Toolchain |
| --- | --- | --- |
| `python` | `python:3.12-slim` | Python 3.12, pip, venv |
| `node` | `node:22-slim` | Node.js 22, npm |
| `rust` | `rust:1-slim-bookworm` | Rust, Cargo, gcc (`CARGO_HOME=/tmp/cargo`) |
| `php` | `php:8.3-cli` | PHP 8.3, Composer 2 (`COMPOSER_HOME=/tmp/composer`) |

The runner reports its profiles (`profile:python` ...); `create_workspace` with another one is refused (`unknown_profile`).

## Network policy and dependency installation

Workspace containers never have a network interface besides loopback. Dependencies come in only through a runner-mediated
egress bridge, and only when three parties agree:

1. **The runner's owner** sets `policy.network` to `registries` and lists hosts in `policy.egress_hosts` (exact names such
   as `pypi.org`, or `*.example.org` for the names below it). Default: `none`, no hosts. `identity::REGISTRY_HOSTS`
   lists the registries of the supported toolchains as a starting point: `pypi.org`, `files.pythonhosted.org`,
   `registry.npmjs.org`, `index.crates.io`, `static.crates.io`, `repo.packagist.org`, `api.github.com`,
   `codeload.github.com` (Composer downloads packages from GitHub).
2. **The workspace** is created with `network: "registries"` (default `none`; refused on a runner without the policy).
3. **The command** asks for it: `start_execution` with `network: "registries"` (refused in a workspace without it).

For such a command the runner starts `fullrepo-helper proxy` in the container: an HTTP `CONNECT` proxy on the container's
loopback, set as `HTTPS_PROXY`/`HTTP_PROXY` for that command (pip, npm, Cargo and Composer honour them). Each connection
travels as frames over the `docker exec`'s standard streams to the runner, which decides it:

| Check | Refused with |
| --- | --- |
| `CONNECT` only (plain HTTP proxying is refused by the helper) | `405` |
| Port 443 only | `only port 443 (HTTPS) is allowed` |
| A host name, never an address literal | `addresses are not allowed, only host names` |
| The name matches `egress_hosts` | `... is not an allowed host` |
| Every resolved address is public (no loopback, private, link-local/metadata, shared, reserved, documentation, multicast; IPv4-mapped IPv6 judged by its IPv4 address; no 6to4/Teredo) | `... resolves to a non-public address` |
| No resolved address belongs to the runner host itself (a public name pointing back at the host's own services) | `... resolves to an address of this runner host` |
| The name is resolved once per connection and the connection goes to an address that was checked: a second, different DNS answer (rebinding) never reaches a socket | (by construction) |
| Before anything is connected, the tunnel's first bytes must be a TLS ClientHello whose server name is the `CONNECT` host: no plain protocols over 443, no other site of a shared CDN behind an allowed name (domain fronting) | `not a TLS handshake`, `the TLS server name X is not Y`, `the TLS handshake names no server` |
| Bytes of the execution within `egress_bytes` (512 MiB); only forwarded bytes count | connections closed, `stopped: the execution used its N bytes` |
| At most 32 connections at once | `too many connections` |

TLS is end to end: the runner never terminates it and holds no certificate, so the program in the workspace validates the
registry's certificate as usual. A redirect to another host is a new `CONNECT` and passes the same checks. Frames that
workspace code might write into the bridge's pipe are decided the same way: every decision is the runner's.

Refusals and the first connection to each host appear in the execution's `stderr` as `[fullrepo network] ...`; the
execution's `networkUsage` counts connections, refusals and bytes. The bridge ends with the command: later commands have
no network again, and what was installed stays in the workspace (`.venv`, `node_modules`, the Cargo cache in `/tmp`).
Name resolution happens on the runner host, so the workspace cannot use DNS either. The egress originates from the
runner host's network: put the runner where reaching the listed registries is acceptable.

## Workspaces from a repository

`create_workspace` takes `ref` (a branch, tag or commit; default: the default branch). The server resolves it to one exact
commit, recorded as the workspace's base, and writes that commit's files into the workspace through the runner (batches
of at most 1 MiB, larger files in parts; refused when the files do not fit `disk_mb`). The workspace's changes are its
files against the base commit; files ignored by the default rules (`node_modules/`, `.venv/`, `venv/`, `__pycache__/`,
`*.pyc`, `target/`, `vendor/`, caches) or by the repository's `.gitignore` and `.fullrepoignore` count only when the base
commit has them. `commit_workspace` commits them to a branch as one ordinary commit: everything a commit through the API
must pass (permission, task branch, protected branches, expected parent, path rules, repository rules, secret scan)
applies; afterwards the base is the new commit. Symbolic links and other special files are never committed.

## Install a runner (Linux, rootless Docker)

Use a machine or VM that belongs to the runner's owner only.

1. Rootless Docker for a dedicated, unprivileged account (Docker's
   [rootless guide](https://docs.docker.com/engine/security/rootless/)): `newuidmap`/`newgidmap`, a subordinate UID and GID
   range in `/etc/subuid` and `/etc/subgid`, and the engine as a **user systemd service** with cgroup v2 delegation (the
   default `Delegate=pids memory cpu` of `user@.service` on current distributions). Without delegation the engine
   cannot enforce memory, CPU or process limits, and the runner refuses it.
2. Build the [approved sandbox images](#approved-sandbox-images) in that engine (or `docker load` them). The runner never pulls.
3. Install the `fullrepo-runner` binary (built from `cli/crates/fullrepo-runner`; `cargo build --release -p fullrepo-runner`).
4. Check the engine: `fullrepo-runner check` after enrolling (below) prints the isolation it will report, for example
   `{"engine":"rootless","runtime":"runc","cgroup":"2","network":"none"}`.
5. For Rust or larger projects raise `memory_mb`, `disk_mb` and `tmp_mb` (below); a Rust build needs about 1 GB of
   memory and several hundred MB of disk.

## Enroll

1. In FullRepo, signed in through SSO (not with a personal token, not as an AI), create a one-time token for the
   repositories whose code may run on this runner. You need push permission on each:

   ```sh
   curl -X POST https://fullrepo.example/api/runners/enrollments \
     -H "Authorization: Bearer $SSO_TOKEN" -H 'Content-Type: application/json' \
     -d '{"name":"my workstation","repositories":["my-repo"]}'
   # -> {"enrollToken":"fre_...","expiresAt":"..."}   valid 15 minutes, once
   ```

2. On the runner machine, as the runner account (the token in the environment, not on the command line):

   ```sh
   export FULLREPO_RUNNER_STATE=$HOME/.fullrepo-runner   # created with mode 0700
   FULLREPO_RUNNER_TOKEN=fre_... fullrepo-runner enroll --hub https://fullrepo.example
   ```

   The runner creates an Ed25519 key in the state directory (`identity.key`, mode 0600), sends only the public key,
   and stores the server's hub signing key and its owner's ID in `config.json`.

3. Optionally adjust `config.json` → `policy` (the server can ask for less, never for more):

   | Field | Default | Meaning |
   | --- | --- | --- |
   | `images` | `fullrepo-sandbox-{python,node,rust,php}:1` | Image per profile; must already be in the engine |
   | `max_workspaces` | 2 | Sandboxes on this runner at once |
   | `cpus`, `memory_mb`, `pids`, `disk_mb`, `tmp_mb` | 1, 512, 128, 64, 64 | Ceilings per workspace (`disk_mb`, `tmp_mb` are in memory too) |
   | `exec_timeout_s`, `ttl_s`, `log_bytes` | 600, 14400, 1 MiB | Per execution, per workspace, output kept |
   | `host_reserve_mb` | 512 | Memory left for the host when all workspaces are full |
   | `engine_host` | empty (`DOCKER_HOST`) | This runner's engine, e.g. `unix:///run/user/1001/docker.sock` |
   | `allow_rootful_engine`, `allow_shared_engine` | false | See the trust model |
   | `key_max_age_days` | 30 | The runner replaces its own key after this; 0: only on request |
   | `network` | `none` | `none`, or `registries`: see [network policy](#network-policy-and-dependency-installation) |
   | `egress_hosts` | empty | Hosts network executions may reach on port 443 |
   | `egress_bytes` | 536870912 | Bytes one network execution may transfer |

4. Run it, best as a user systemd service with restart on failure:

   ```sh
   fullrepo-runner run
   ```

   It refuses to start if the state directory is accessible to others, the key file is not 0600, the engine cannot
   enforce limits, the engine is rootful (unless allowed) or holds another runner's sandboxes.

HTTPS is required; plain HTTP is accepted only for a loopback address (tests). The runner trusts public CAs and the
system store, so a server with a private CA works when that CA is in the system store or in `SSL_CERT_FILE`. Certificates
are always validated, for enrollment and for the connection: an unknown CA or a certificate for another name is refused
(tested, [S2 report](AI-CODING-S2-REPORT.md#https)); there is no option to turn this off.

## Operate

| Action | How | Effect |
| --- | --- | --- |
| List | `GET /api/runners` | `status`: `online`, `offline`, `paused`, `unsupported`; `isolation`; `lastSeenAt`; `keyRotatedAt` |
| Pause, resume | `POST /api/runners/{id}/pause`, `/resume` (owner; not an AI, not a task token) | Paused: no new workspaces; running work continues |
| Change repositories | `PUT /api/runners/{id}/repositories` `{"repositories":[...]}` (owner, SSO, push on each) | Workspaces of a removed repository end within one supervisor round |
| Revoke | `DELETE /api/runners/{id}` (owner, not an AI) | Connection closed (`4401`), running executions `lost`, workspaces `failed`; the runner removes all its sandboxes and exits; it cannot reconnect |
| Rotate the runner key | `fullrepo-runner rotate-key`, or automatically after `key_max_age_days` | See below |
| Rotate the hub key | Server configuration, see below | Runners switch without enrolling again |
| Remove sandboxes by hand | `fullrepo-runner cleanup` | Removes this runner's containers only (by label) |

### Runner key rotation

The running process, on request or by age: it creates `identity.key.next`, proves possession by signing
`fullrepo-runner-key\n<runner id>\n<new public key>` with it, and sends that over its authenticated session. The server
stores it as the offered key and answers `key.rotated`; the runner then moves the new key into place. The next
connection signs in with the new key, which replaces the old one on the server; from then on the old key gets `4401`. A
crash in between loses nothing: until the new key signs in, the old one still works, and the runner offers the same new
key again. A key already used by any runner is refused.

### Hub signing key rotation

1. Generate a new key: `openssl rand -base64 32`.
2. Restart the server with `FULLREPO_RUNNERS_SIGNING_KEY=<new>` and `FULLREPO_RUNNERS_PREVIOUS_SIGNING_KEY=<old>`.
   Every connecting runner receives the new public key in `ready`, endorsed by a signature of the old key over
   `fullrepo-hub-key\n<new public key>`; it verifies that with the key it trusts, stores the new one and uses it from then
   on. The server signs all jobs with the new key.
3. Once every runner has connected (`lastSeenAt` after the restart), remove the previous key. A runner that was offline
   during the whole window must enroll again.

## Server configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `FULLREPO_RUNNERS_ENABLED` | `false` | Off: no runner routes, tables, tools or background work |
| `FULLREPO_RUNNERS_SIGNING_KEY` | none, required when on | Base64 of 32 bytes; signs jobs |
| `FULLREPO_RUNNERS_PREVIOUS_SIGNING_KEY` | empty | During a hub key rotation only |
| `FULLREPO_RUNNERS_MAX_WORKSPACES_PER_USER` | 3 | Open workspaces per user |
| `FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE` | 30 | Executions a user may start per minute |
| `FULLREPO_RUNNERS_BATCH_MAX_LIFETIME_SECONDS` | 86400 | Absolute lifetime of a command batch |
| `FULLREPO_RUNNERS_RETENTION_DAYS` | 30 | Finished executions, their logs and ended workspaces are deleted after this |

The runner tables are created when the feature is on (idempotent `src/runners/schema.sql`), not by a numbered
migration, so that switching back to an older server image keeps working.

## Job lifecycle

| Stage | Guarantee |
| --- | --- |
| Assign | Signed by the hub key over job ID, attempt, tool, deadline (25 s) and the SHA-256 of the canonical input, which names the runner and its owner |
| Accept | The runner checks signature, runner, owner, deadline and that it has not seen the job ID; it records the ID on disk **before** running it, so a replay after a restart is refused. Not accepted within 30 s: the execution `failed`, it did not run |
| Run | One execution per workspace, started only while the workspace is ready (checked under a row lock, so a destroy, withdrawal or expiry cannot cross it); a lease of 60 s extended by every ping (15 s) and log message |
| Log | Sequence numbers with acknowledgements; a repeated chunk is stored once; at most 1 MiB per execution; known credential shapes are replaced by `[REDACTED]` before storage, also in the stored command |
| Result | Accepted only from the runner the job was assigned to, only once, only while `running`; anything else gets `job.revoked` |
| Cancel | `cancel_execution` or destroy; the runner kills every process of the workspace |
| Lost | Lease expired or the runner revoked: `lost`, never repeated (commands have side effects) |
| Withdrawn | Owner disabled, push permission or task token gone, runner no longer allowed for the repository: the execution `cancelled`, the workspace removed, an audit event `workspace.withdrawn` |
| Expire | Workspace TTL 1 to 240 minutes; a running execution is cancelled with it; the runner also removes expired sandboxes by its own clock |

### Batches (O1)

`run_batch` starts up to 20 commands one after another in one workspace (sandbox or native). The server drives them;
each started step is an ordinary execution (`batchId`, `batchStep` in its view), with its own logs, output,
cancellation and recovery. Nothing changes for runners or agents: steps arrive as ordinary `exec.run` jobs.

| Rule | Behaviour |
| --- | --- |
| Admission | The first step is admitted together with the batch: if the rate, the workspace or a running execution refuses it, no batch is created |
| Before every step | The caller is loaded again (account active, token not revoked, expired or orphaned), then the same checks as `start_execution`: repository push permission, task-token workspace ownership, workspace ready, runner allowed and online, native project `exec` flag |
| Lifetime and credential | A batch lives at most 24 h (`FULLREPO_RUNNERS_BATCH_MAX_LIFETIME_SECONDS`). No new step starts after that, after a Keycloak bearer's `exp`, or once the web session is gone or expired; the batch then ends `failed` with `endReason` `batch_expired`, `authorization_expired` or `authorization_revoked`. A step already running finishes. Tokens are never stored or refreshed |
| Rate | Every step counts against `max-executions-per-minute`. A step the rate holds back (or a runner that is reconnecting) waits up to 60 s, then the batch fails with `execution_rate_limited` (or `runner_offline`); nothing that did not start is counted |
| Exclusivity | One running batch per workspace; while it runs, `start_execution` and another `run_batch` in that workspace get `409 execution_running` |
| Stop rule | A non-zero exit, refusal or timeout ends the batch `failed` unless the step has `continueOnError`; remaining steps are `skipped` |
| Cancel | `cancel_execution {batchId}` (or cancelling the running step): the step is cancelled, no further step starts, the batch is `cancelled` |
| Lost / interrupted | The batch ends `interrupted`; the step is never started again and later steps are not started |
| Restart | Progress is in PostgreSQL. The supervisor resumes running batches; a step is started at most once (unique `(batch_id, batch_step)`). Env values and commands that held a credential are kept only in memory: a batch that still needs them after a restart ends `interrupted` instead of running without them |
| Storage | Commands are stored with known credential shapes replaced; env values never; batches follow `retention-days` |
| Not supported | Parallel steps, `pty`, per-step `network: registries`, conditions or variables |

### Bulk file operations (O2/O3)

`read_workspace_files` reads up to 20 files in one call through the runner's existing `fs.read_many` (plus `fs.hash`
for `knownHash` and, on native devices, `fs.read_range` for byte ranges). `apply_workspace_changes` changes up to 50
files in one call (details and guarantees: [optimization/O2-O3-REPORT.md](optimization/O2-O3-REPORT.md)).

| Rule | Behaviour |
| --- | --- |
| Checks first | Request shape, paths, one operation per file (case-insensitive, no file inside another's path), repository push permission, task-token workspace ownership, native project `write` flag, runner capabilities, then one `fs.hash` of every path and one `fs.read_many` of every edited or patched file. Any problem: nothing is changed, `status: refused` |
| Apply | In order, one runner job per operation (`fs.write`/`fs.delete`/`fs.move`), each with the hash just checked (`""` for create): a file changed meanwhile is never overwritten |
| Not atomic | The first failure stops the request; earlier operations stay applied, later ones are `not_applied`; nothing is rolled back |
| No retry | An operation whose answer never came is checked read-only (`fs.hash`): `applied`, `not_applied` or `unknown`. It is never sent again |
| Idempotency | With `idempotencyKey`, the result (paths, hashes, statuses; no content) is kept in `fullrepo_workspace_changes`; a repeat returns it. Follows `retention-days` |
| Time | The whole call ends within 26 s, inside the MCP call timeout; operations not started by then are `not_applied` |
| Move | Needs the optional runner capability `fs.move` (native agents from this release). Sandbox runners and older agents: `409 runner_unsupported`, nothing changed, no copy-and-delete fallback |

