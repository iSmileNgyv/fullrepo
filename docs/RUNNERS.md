# Runners: installation, enrollment and operation

Status: S2, **experimental and off by default**. Not deployed to production. See the
[S2 report](AI-CODING-S2-REPORT.md) for what was verified and what was not.

A runner is a process on a machine of its owner. It connects **outbound** to FullRepo over HTTPS (a WebSocket on
`/runner/v1`), receives signed jobs, and runs them in locked-down containers of a container engine on that machine.
FullRepo never connects to a runner: no inbound port, no SSH.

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
swap equal to memory, CPU quota, PID limit, `nofile` and `core` ulimits, a size-limited `tmpfs` `/workspace` and `/tmp` (in memory, counted
towards the memory limit, `noexec` by the engine's default, so compiled binaries cannot run there until S3); no bind mounts, volumes, devices,
host namespaces or engine socket.

After creating it, the runner reads the container back from the engine (`docker inspect`) and compares every one of these
restrictions with what the engine actually applied, and also that the OOM killer is on, no kernel parameter (`sysctl`)
is set, and the `/tmp`, shared memory and `ulimit` values are the ones requested. A difference (a daemon default, a plugin, another runtime) removes
the container before any work reaches it and answers `isolation_failed`.

Files go in and out through a helper inside the container that opens every path component with `O_NOFOLLOW`; nothing of
the host is ever mounted.

## Install a runner (Linux, rootless Docker)

Use a machine or VM that belongs to the runner's owner only.

1. Rootless Docker for a dedicated, unprivileged account (Docker's
   [rootless guide](https://docs.docker.com/engine/security/rootless/)): `newuidmap`/`newgidmap`, a subordinate UID and GID
   range in `/etc/subuid` and `/etc/subgid`, and the engine as a **user systemd service** with cgroup v2 delegation (the
   default `Delegate=pids memory cpu` of `user@.service` on current distributions). Without delegation the engine
   cannot enforce memory, CPU or process limits, and the runner refuses it.
2. Load the sandbox image into that engine. The runner never pulls: `docker pull python:3.12-slim` (or `docker load`).
3. Install the `fullrepo-runner` binary (built from `cli/crates/fullrepo-runner`; `cargo build --release -p fullrepo-runner`).
4. Check the engine: `fullrepo-runner check` after enrolling (below) prints the isolation it will report, for example
   `{"engine":"rootless","runtime":"runc","cgroup":"2","network":"none"}`.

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
   | `images` | `{"python":"python:3.12-slim"}` | Image per profile; must already be in the engine |
   | `max_workspaces` | 2 | Sandboxes on this runner at once |
   | `cpus`, `memory_mb`, `pids`, `disk_mb` | 1, 512, 128, 64 | Ceilings per workspace |
   | `exec_timeout_s`, `ttl_s`, `log_bytes` | 600, 14400, 1 MiB | Per execution, per workspace, output kept |
   | `host_reserve_mb` | 512 | Memory left for the host when all workspaces are full |
   | `engine_host` | empty (`DOCKER_HOST`) | This runner's engine, e.g. `unix:///run/user/1001/docker.sock` |
   | `allow_rootful_engine`, `allow_shared_engine` | false | See the trust model |
   | `key_max_age_days` | 30 | The runner replaces its own key after this; 0: only on request |
   | `network` | `none` | The only network policy until the egress proxy (S3) |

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
