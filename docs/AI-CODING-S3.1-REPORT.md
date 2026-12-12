# AI Coding: S3.1 report, Universal Native Agent

Date: 2026-12-12. Scope: connect the user's own computer or development server to FullRepo, so authorized AI clients
work there through MCP with a lightweight Rust agent, next to the S3 sandbox.

**S3.1 is implemented, accepted on macOS and Linux, deployed to production and accepted there with a real AI client
(ChatGPT Plus).** Windows is not implemented. `feat/s3.1-native-agent` was merged into `main` (`6d087bf`) and deployed on
2026-12-12 with runners and native sessions on ([deployment record](AI-CODING-S3.1-DEPLOYMENT-PLAN.md#deployment-record-2026-12-12)).
The [production acceptance](#production-acceptance-with-chatgpt-plus) passed 10 of 10 stages.

## Status

| Item | State |
| --- | --- |
| S3 | Merged into `main` with a merge commit and pushed without force (`a19498f..679a38c`). The sandbox backend is unchanged and still available |
| S3.1 code | `feat/s3.1-native-agent`, [commits below](#commits) |
| macOS native acceptance | Passed: [native suite](#native-acceptance-macos) (7 scenarios, real commands on this Mac, no container engine) and [`fr agent` end to end](#fr-agent-end-to-end-macos) (9 scenarios, release binaries) |
| Linux native acceptance | Passed on the S2/S3 host (`lifehub`, Ubuntu 24.04, x86_64), isolated: [native suite](#linux) 7/7 as an unprivileged user with only a loopback interface, `fr agent` end to end 9/9. Test resources removed, host unchanged by the run |
| Windows | **Not implemented**, so not verified. `fr` still builds for Windows (`cargo check --target x86_64-pc-windows-gnu`), but without `fr agent` |
| Regressions (S1 authoring, S2/S3 runner and workspace tests) | `cargo test --workspace` passed: 65 test binaries, 604 tests, 0 failures ([evidence](../deploy/s3.1-acceptance/evidence/03-regressions-macos.txt)). Container tests are ignored here, as in S2/S3; S3 images and container suites were not rerun ([why](#what-was-not-rerun)) |
| Production | Deployed `6d087bf` on 2026-12-12, runners and native sessions on, 55.6 s downtime ([record](AI-CODING-S3.1-DEPLOYMENT-PLAN.md#deployment-record-2026-12-12)) |
| Real AI client acceptance | Passed in production: ChatGPT Plus through the MCP connector and the native agent on the owner's Mac, 62/62 tools, 10/10 stages ([below](#production-acceptance-with-chatgpt-plus)) |

## Architecture

The native agent is a **second backend of the existing runner protocol**, not a new service:

| Reused (S2/S3) | Added for native |
| --- | --- |
| Enrollment with a one-time token created by a person signed in through SSO; Ed25519 identity; signed assignments bound to runner and owner; replay protection recorded on disk | `kind: native` at enrollment; `backend:native`, `os:*`, `restriction:none` and one `project:<name>:<flags>:<repository>` entry per shared directory, reported as capabilities at every connection |
| Outbound WebSocket, heartbeats, leases, acknowledged sequence numbers, reconnection with backoff, key rotation, hub key handover, pause, revocation | A reload of the shared projects every 10 s; on a change the agent reconnects to report them |
| Workspace and execution records, REST handlers, MCP tools, idempotency keys, rate limit, audit, withdrawal supervisor, retention | Workspace `profile: native` with `project`. Executions gain `pty`, `recovered_at`, `output` and the status `interrupted` (additive schema; the status list is replaced idempotently) |
| `fsops` of the sandbox helper (every path component opened with `O_NOFOLLOW`, hash-checked writes, search, manifest) | The same code runs in the agent with the shared directory as root, plus `read_range` |
| Changes and `commit_workspace` through the S1 commit path (permissions, task branch, protected paths and branches, rules, secret scan) | The base commit is the checkout's own commit when the server has it |

The execution-backend abstraction is minimal. `Agent` holds a sandbox (S3) or a `Native` (S3.1), and `perform`
dispatches to one or the other. The server branches only where the semantics differ: opening a session instead of
materializing a commit, timeouts, terminals, and ranges. There is no second runner, protocol or tool set.
`SandboxProvider` stays deferred, as in S3.

## Implementation

| Requirement | Implementation |
| --- | --- |
| Agent in the existing Rust CLI | `fr agent setup \| share \| unshare \| start \| run \| stop \| status \| end-sessions \| autostart` (`cli/crates/fullrepo-cli/src/agent.rs`). Linux and macOS; the module is not built on Windows |
| Device registration and naming | `setup` signs in through the identity provider's device flow (a person, with SSO) and enrolls with `--name` (default: the host name). On a registered device it adds repositories, again only after signing in |
| Project registration | `share [DIR] --repository KEY [--read-only] [--allow-exec] [--allow-pty]`. A project belongs to one repository, and the server and the device both check that. Refused: `/`, the home directory, the agent's own directory, the same path under two names |
| Capability discovery | `list_runners`: `kind`, `projects[]` with `write`, `exec`, `pty`, plus the existing status and host |
| Automatic reconnection | The S2 backoff (1 s up to 60 s). Commands are not tied to the connection |
| Optional startup on login | `autostart on/off`: a LaunchAgent (macOS) or a user systemd unit (Linux); off by default |
| Sessions | `create_workspace {runnerId, project}`: default 8 hours, up to 7 days, up to 16 per user (sandboxes keep their own limit of 3). Persisted on the device across agent restarts. `destroy_workspace` ends a session and never deletes files |
| Read, search, create, targeted edits, batch reads, hashes | The S3 file tools on the real directory: `edit_workspace_file` (several exact replacements, `expectedHash`), `write`/`delete` with `expectedHash`, batch reads for changes, `read_workspace_file_range` with `wholeHash` |
| Native shell commands | `/bin/sh -c` in the project directory, as the agent's OS account, with a minimal environment. `workingDirectory` is reached without following links. Timeouts up to 86400 s are enforced on the device. One command at a time per session |
| Asynchronous and long-running commands, exit codes, stdout and stderr | Each command runs under a **detached supervisor** (the `fr` binary re-executed in its own session and process group). It spools stdout and stderr to `~/.fullrepo-agent/runs/<id>/`, enforces the timeout, kills what the command leaves in its group and records the exit status atomically. The agent streams new output as acknowledged log entries |
| PTY, input, interruption | `start_execution {pty: true}` (only with `--allow-pty`); `send_execution_input {data, signal}` with `interrupt` (Ctrl-C through the terminal), `eof`, `terminate`, `kill`. A plain command takes signals only. Input is sent as a **signed** job (`exec.input`) and audited by size only |
| Bounded output, cursors, truncation | Server log up to `maxOutputBytes` (1 MiB) with `logTruncated`; `get_execution_logs` with `after`/`nextAfter`; `outputOnDevice` (`stdoutBytes`, `stderrBytes`, `dropped`) |
| Local artifacts and ranged reads | `read_execution_output` (full output on the device by byte range) and `read_workspace_file_range` (any file, by byte range). At most 128 KiB per MCP call, 1 MiB per REST call |
| Disk quotas and retention | 256 MiB per stream and command (the rest is counted as `dropped`). Spools are deleted 24 h after the result was handed over, or earlier above 2 GiB in total, oldest first |
| Recovery | See [sessions and recovery](#sessions-and-recovery) |
| Duplicate execution | `idempotencyKey` returns the first execution. Delivered jobs are recorded on disk before they run, so a repeated delivery is refused. A recovered command is followed, never started again |
| Authorization | Device bound to its owner (others get `runner_not_found`); project bound to its repository (`project_not_allowed`); `exec` and `pty` checked by the server before starting and by the device before running (`not_authorized`); read-only projects refuse writes; the S2 supervisor ends sessions whose access was withdrawn |
| Local termination, revocation | `fr agent end-sessions`, `unshare`, `stop`; `DELETE /api/runners/{id}` revokes the device, and the agent ends its sessions and exits with the files untouched |
| Server switch | `FULLREPO_RUNNERS_NATIVE_ENABLED` (default `false`): `create_workspace` on a device answers `native_disabled` |

### Sessions and recovery

| Event | Result | Verified |
| --- | --- | --- |
| Agent crash or `kill -9`, then a restart | Command continues; output and result are recovered: `completed`, `recovered: true`, ran once | Native suite (runtime torn down) and e2e (`kill -9` of the real process) |
| Agent away longer than the 60 s lease | `lost`, then taken back as `running` when the device reports the job again (session open, within its time limit, nothing else running), then `completed` with `recovered: true` | Native suite |
| `fr agent stop` | Command killed, `interrupted` after the next start, not repeated | Both |
| Terminal and an agent restart | `interrupted` | Native suite |
| Host down (no supervisor, no exit status, other boot ID) | `lost`, not repeated | Native suite (supervisor and process group killed) |
| `end-sessions`, `unshare`, expiry | `cancelled`, session ended, files kept | Both |
| MCP timeout, network loss | Nothing stops on the device; the client polls again | By construction (commands are independent of the connection); network loss itself was simulated by stopping the agent process, not by cutting a link |

The server also revokes, on every heartbeat, jobs the device still holds but the server has already ended, so the
device stops them. That applies to sandbox runners too.

## MCP contracts

Three tools were added (62 in total when runners are on), and four existing tools gained arguments:

| Tool | Arguments | Result |
| --- | --- | --- |
| `send_execution_input` | `repo`, `executionId`, `data?` (≤ 64 KiB), `signal?` (`interrupt`, `eof`, `terminate`, `kill`) | `executionId`, `bytes`, `signal`. Errors: `no_terminal`, `not_running`, `not_native` |
| `read_execution_output` | `repo`, `executionId`, `stream?`, `offset?`, `length?` (≤ 128 KiB) | `offset`, `length`, `size`, `eof`, `complete`, `dropped`, `text` (UTF-8, redacted) or `content` (Base64) with `encoding` |
| `read_workspace_file_range` | `repo`, `workspaceId`, `path`, `offset?`, `length?` (≤ 128 KiB), `wholeHash?` | `path`, `offset`, `length`, `size`, `eof`, `sha256`, `hashOf`, `text` or `content`, `encoding` |
| `create_workspace` | `+ project`; `ttlMinutes` up to 10080 for sessions | `backend`, `project`; `source.commit` is the checkout's commit when known |
| `start_execution` | `+ pty`; `timeoutSeconds` up to 86400 in sessions (600 in sandboxes) | `pty`, `recovered`, `outputOnDevice`; status `interrupted` |
| `list_runners` | | `kind`, `projects` |
| `destroy_workspace` | | Description: ends a session and keeps the device's files |

REST: `POST .../executions/{id}/input`, `GET .../executions/{id}/output`, `GET .../workspaces/{id}/files/range`.
Usage: [NATIVE-AGENT.md](NATIVE-AGENT.md), [MCP.md](MCP.md#öz-kompüterinizdə-işləmək-s31-native-eksperimental).

## Native acceptance (macOS)

macOS 27 (arm64), test PostgreSQL in the project's documented container (`fullrepo-test-pg`, loopback only), isolated
schemas, temporary directories. No container engine was used for the native parts, and no personal files or other
services were touched. Evidence: [`01-native-macos.txt`](../deploy/s3.1-acceptance/evidence/01-native-macos.txt) on
`798e231`.

| # | Acceptance item | Result |
| --- | --- | --- |
| 1 | Agent enrollment, device discovery | Passed: `kind: native`, projects with flags; `native_disabled` while the server switch is off |
| 2 | Native execution without Docker | Passed: Python, exit code 3, stdout and stderr, project directory as working directory, the agent's own environment not passed on |
| 3 | File read, search, targeted edit | Passed: edit with `expectedHash` lands on disk, a stale hash is `conflict`, a symbolic link is `symlink_refused` |
| 4 | PTY input and interruption | Passed: prompt, typed `world\n`, `hello world`, Ctrl-C ends it; `no_terminal` for plain commands; SIGINT gives exit 130 |
| 5 | Long-running commands, incremental output | Passed: 6 log batches read with the cursor while the command ran; the timeout ends a command (`timed_out`); a 24 h limit is accepted |
| 6 | Large local HTTP response | Passed: 58,288,901 bytes of JSON served by a local `http.server`, downloaded and parsed on the device (400,000 items); 47 bytes of output reached the server |
| 7 | Local artifact retrieval | Passed: the saved response read in 128 KiB ranges with its whole-file SHA-256; 3,000,000 bytes of output kept on the device and read by range while the server stored 65,536 |
| 8 | Disconnect, reconnect, agent restart, interrupted processes | Passed: see the [table above](#sessions-and-recovery); every marker file written exactly once |
| 9 | Duplicate rejection | Passed: the same `idempotencyKey` gives one execution and one run; a second command in a busy session is `execution_running` |
| 10 | Cross-user and unauthorized device rejection | Passed: another user with push permission sees no device (`runner_not_found`, `workspace_not_found`, `execution_not_found`); the owner cannot use the other user's device; a project of another repository is `project_not_allowed`; `exec`, `pty` and writes refused where not shared |
| 11 | Local session termination | Passed: `end-sessions` cancels the running command; `unshare` removes the project and ends its session; revocation ends the agent with the files untouched |
| 12 | S1 authoring, S2/S3 regressions | Passed: workspace suite ([evidence](../deploy/s3.1-acceptance/evidence/03-regressions-macos.txt)); the MCP tool list test now expects 62 tools |

### `fr agent` end to end (macOS)

`cli/e2e/agent.sh`: release binaries, a real server process with runners and native sessions on, the fake identity
provider (device flow), and a temporary `HOME`. Evidence:
[`02-agent-e2e-macos.txt`](../deploy/s3.1-acceptance/evidence/02-agent-e2e-macos.txt). 9 of 9 passed:

- `setup` through the device sign-in, with the key at 0600 in a 0700 directory.
- `share`: commands off by default, a warning when they are allowed, the home directory refused.
- `start`, and `status` as text and JSON.
- An AI client over MCP: discovery, a session on the directory, and a command run through the real `fr` supervisor.
- `kill -9` of the agent: the command went on, was recovered and ran once.
- `stop`: the command is reported `interrupted` after the next start.
- `end-sessions`: the command is `cancelled`.
- `unshare`: the project is no longer offered and its files are untouched.
- `autostart on/off` in the temporary `HOME`.

First-run results, kept apart from the final ones. Five failures, all fixed before the evidence above:

1. A 1 MiB range exceeded the MCP 256 KiB response limit. MCP ranges are now at most 128 KiB.
2. The in-process "crash" left agent tasks alive. The test now runs the agent in its own runtime and tears it down.
3. The test read the status before the device had reconnected.
4. A stop could mark a result as reported that was never delivered. Fixed: nothing is marked after a stop.
5. The status-constraint migration looked the constraint up across all schemas, so a second schema kept the old list.
   Fixed: it now looks at this table only. This one is a real bug that tests caught.

The e2e script had three bugs of its own (a short token name, an unset variable during cleanup, brace expansion of a
JSON argument).

### Linux

Run `frs31-20261212-d0fd` on `lifehub` (178.18.254.121), the shared production host used for S2/S3 (Ubuntu 24.04.4,
kernel 6.8, x86_64, 8 CPUs at a load average of about 15 from its own services). Script:
[`deploy/s3.1-acceptance/run-linux.sh`](../deploy/s3.1-acceptance/run-linux.sh).

The host's containers, images, volumes, networks, users and running services were recorded first. Binaries were built
from `b0ef9cd` in a `rust:1-bookworm` container (the local image, no pull; 4 CPUs, 10 GB). The test PostgreSQL ran in a
container with `--network none`. Every test process ran inside that container's network namespace, which has only `lo`,
in a systemd scope (6 GB, 3 CPUs), so nothing could reach the host's services.

| Suite | Result |
| --- | --- |
| Native suite, as a new unprivileged system user | **7/7 passed** ([evidence](../deploy/s3.1-acceptance/evidence/04-native-linux.txt)): the same scenarios as on macOS, with the Linux boot ID and real processes, terminals and process groups |
| `fr agent` end to end, release binaries, as root inside the namespace (it reaches the test database with `docker exec`) | **9/9 passed** ([evidence](../deploy/s3.1-acceptance/evidence/05-agent-e2e-linux.txt)), including `kill -9` recovery and the systemd user unit. Without a user bus, `autostart` only writes the unit file in the temporary `HOME` |

First run on Linux: the e2e script's permission check failed. `stat -f` is BSD syntax; GNU `stat -f` reports the file
system instead. This was a script bug, fixed in `ce2b73f` (no product change) and verified again on macOS (9/9) before
the Linux rerun.

Afterwards the test container, the test user and the run directory were removed. Containers (64), images, volumes,
networks and running services were identical to before. One user (`aihubacc`, uid 1001) and its `user@1001.service`
appeared during the run; they belong to another project on the host and were left untouched
([evidence](../deploy/s3.1-acceptance/evidence/06-linux-host-before-after.txt)). Per the instructions, the S3 sandbox
images were not rebuilt and the S3 container and regression suites were not repeated.

### What was not rerun

S3 sandbox images and container suites were not rebuilt or rerun. S3.1 does not change the sandbox path
(`Sandbox`, `egress`, the helper binary in the images, materialization). Two shared pieces did change, and both are
covered by the non-container suites:

- The heartbeat now revokes ended jobs, which applies to sandbox runners too.
- `fsops` gained an operation that the images' helper does not need; the version string is unchanged.

The container suites should run with the next Linux acceptance.

## Production acceptance with ChatGPT Plus

Run by the owner on 2026-12-12 (about 21:42 to 21:55 +04:00) against production `https://fullrepo.iso.com.az` (`6d087bf`),
from ChatGPT Plus through the FullRepo MCP connector, with the native agent (`fr` 0.1.0 built from `6d087bf`) on the
owner's MacBook. The only shared project was `~/FullRepoNativeTest/native-agent-test` (repository `native-agent-test`,
files, commands and terminals on). Prompt and checks: [AI-CODING-S3.1-CHATGPT-ACCEPTANCE.md](AI-CODING-S3.1-CHATGPT-ACCEPTANCE.md).

| # | Stage | Result |
| --- | --- | --- |
| 1 | Connector refresh and discovery | Passed: **62 of 62** MCP tools listed; the Mac found as a native runner with its project |
| 2 | Native session | Passed: session on the shared directory |
| 3 | Files: create, read, search, targeted edit | Passed: real files on disk (`calculator.py`, `test_calculator.py`) |
| 4 | Tests | Passed: the Python unit tests were made to fail on purpose, then passed after one targeted fix |
| 5 | Large local data | Passed: a **50 MB local HTTP response** (`http_probe.py`, a local `http.server` on 127.0.0.1) downloaded on the Mac and verified by SHA-256; only the result reached ChatGPT |
| 6 | Asynchronous execution and output | Passed: commands started asynchronously, followed, output read |
| 7 | Terminal | Passed: PTY input and Ctrl-C (`interrupt`) |
| 8 | Workspace diff | Passed: `get_workspace_changes` showed the native changes |
| 9 | Commit | Passed: atomic `commit_workspace` to a task branch |
| 10 | Pull request | Passed: **PR #4** opened in `native-agent-test` and deliberately left **unmerged** |

ChatGPT chose its own file names and probe (a calculator module instead of the prepared `app/stats.py`, a byte stream
instead of JSON); the stages are the ones the prompt asked for.

Independent check on the Mac afterwards, read only ([evidence](../deploy/s3.1-acceptance/evidence/07-chatgpt-plus-production.txt)):
the project holds `calculator.py`, `test_calculator.py`, `http_probe.py` and `acceptance-response.bin`
(50,000,000 bytes). Its SHA-256 `07d7c2d2…a88ead060` equals the SHA-256 of what `http_probe.py` serves, recomputed
separately. The agent is still running and connected with one session open; six command spools are on the device.

**Preserved on purpose:** every test file, the open session, the spools, the `native-agent-test` repository and its
branch, and the open PR #4. Nothing was cleaned up.

Found during the check: `fr status` run in a directory that is not a FullRepo checkout but lies under the home directory
reports `corrupted repository: .fullrepo/HEAD is missing`, because the repository search reaches `~/.fullrepo`, which
holds only `credentials.json`. Cosmetic, present since `fr login` (S1); fixed in S3.2.

## Security limitations

- **Native execution is not a sandbox.** Commands have every permission of the agent's OS account: files outside the
  project, network, SSH agent, credentials in the home directory, and the Docker socket if the account can use it. The
  working directory and the file tools' confinement are not a boundary for commands.
- **No OS restriction is enforced**, and none is reported as enforced (`restriction:none`). Landlock (Linux) and
  `sandbox-exec` (macOS) write confinement were considered and left for later rather than offered half-done.
- Authorization is the control: two switches, off by default (server, and project on the device); device bound to its
  owner; project bound to its repository and push permission; audit of sessions, commands and input (input by size
  only); local termination and revocation.
- A compromised server, owner account or AI token with access to an `exec` project can run anything the account can.
  Use a dedicated OS account, VM or development server without production credentials.
- Terminals do not survive an agent restart.
- Output sent in the moment between an agent crash and its delivery can be missing from the server's log. It is still
  on the device and readable with `read_execution_output`.
- Single server instance, as in S2: connections and waiting calls are not shared between server instances.

## Deliverables

| Deliverable | Where |
| --- | --- |
| Implementation | `fullrepo-runner/src/native.rs`, `agent.rs`, `identity.rs`, `protocol.rs`; `fullrepo-sandbox-helper/src/fsops.rs`; `fullrepo-cli/src/agent.rs`, `agent/autostart.rs`; `fullrepo-server/src/runners.rs`, `runners/workspaces.rs`, `runners/workspaces/native.rs`, `runners/schema.sql`, `config.rs`, `mcp/tools/workspace.rs` |
| Focused tests | `fullrepo-server/tests/native.rs` (own harness, so it can act as the supervisor), unit tests in `native.rs`, `protocol.rs`, `fsops.rs`, `autostart.rs`, the MCP tool list test |
| Acceptance | `cli/e2e/agent.sh`; evidence in `deploy/s3.1-acceptance/evidence/` |
| Installation and usage | [NATIVE-AGENT.md](NATIVE-AGENT.md) |
| Deployment and rollback plan (not executed) | [AI-CODING-S3.1-DEPLOYMENT-PLAN.md](AI-CODING-S3.1-DEPLOYMENT-PLAN.md) |
| MCP contracts | [Above](#mcp-contracts), [MCP.md](MCP.md) |
| Security | [Above](#security-limitations), [NATIVE-AGENT.md](NATIVE-AGENT.md#native-execution-is-not-a-sandbox), [threat model](AI-CODING-THREAT-MODEL.md) |
| Roadmap | [AI-CODING-PLAN.md](AI-CODING-PLAN.md#implementation-phases), [ROADMAP.md](../ROADMAP.md): S3.1, S3.2, S4 browser and visual testing, S5 development continuity and AI handoff, S6 management UI, S7 optional AI Hub integration, S8 final acceptance |

## Commits

| Commit | Content |
| --- | --- |
| `679a38c` | Merge of S3 into `main` (pushed, no force) |
| `798e231` | S3.1 implementation, tests, e2e script, documentation, plan and roadmap |
| `1696bcc`, `428c5d7` | macOS evidence and this report |
| `b0ef9cd` | e2e script: `SKIP_BUILD`, configurable test PostgreSQL container (the Linux binaries were built from here) |
| `ce2b73f` | Linux run script; portable permission check in the e2e script |
| `6d087bf` | Merge into `main`, deployed to production |
| `6a37f7d` | Deployment record, ChatGPT Plus refresh instructions and acceptance prompt |
