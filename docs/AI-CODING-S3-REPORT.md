# AI Coding: S3 report

Date: 2026-12-12. Scope: development workspaces and controlled execution on a user-owned runner, through MCP.

**S3 is implemented and accepted on a real Linux host. It is not deployed, not merged and not pushed**: it is on the
local branch `feat/s3-workspaces`. Runner functionality stays off everywhere (`FULLREPO_RUNNERS_ENABLED=false` is the
default; production has no runner variable). S4 is not started. The execution architecture is up for the owner's review
after this report.

## Status

| Item | State |
| --- | --- |
| S2 | Closed 2026-12-12 within its single-server, single-owner trust model; merged into `main` and pushed (`6b0c76d..a19498f`, fast-forward, no force) ([S2 report](AI-CODING-S2-REPORT.md#closing-summary)) |
| S3 code | `feat/s3-workspaces`, [commits below](#commits); local only |
| Automated tests | All essential suites pass on the final code; first-run failures kept [separately](#first-run-results) |
| Real Linux acceptance | Passed on a separate environment (`frs3-20261212-d902`) with rootless engines of two OS users |
| Test resources | All removed; the host's containers, volumes, networks, images and running services identical before and after |
| Production | Unchanged: S3 not deployed, runners off |

## Implementation

| Requirement | Implementation |
| --- | --- |
| Workspaces from an authorized repository, branch and exact base commit | `create_workspace` takes `ref` (branch, tag or commit; default the default branch); the server resolves one exact commit, stores it as the workspace's base with its branch, and checks `push` permission and the runner's ownership and allowed repositories as in S2 |
| Materialize source into an isolated workspace | The server writes the commit's files into the sandbox through the runner protocol (`fs.unpack`), in batches of at most 1 MiB, larger files in parts; refused before sending when the files exceed `disk_mb`. No checkout credential ever reaches the runner |
| Inspect, list, destroy | `get_workspace` (status, source commit, limits, last executions), `list_runners` (now with `profiles`), `destroy_workspace` (S0) |
| Read, search, create, edit, delete files | `read_workspace_file` (text, or Base64 for binary up to 128 KiB), `list_workspace_files`, `search_workspace` (text or regex, path and glob, ignored folders and binaries skipped), `write_workspace_file`, `edit_workspace_file` (`oldText` exactly once, with the expected hash), `delete_workspace_file` (a file or link, never its target); REST `GET .../artifact` returns a file of up to 1 MiB as it is |
| Commands with working directory, environment, limits, timeouts | `start_execution`: `workingDirectory` (reached without following links), `env` (up to 64 variables; values go to the command on standard input, never on a host command line, and are never stored: only names), `timeoutSeconds` 1-600, `maxOutputBytes`; container limits per workspace through `create_workspace.limits` (CPU, memory, processes, disk, `/tmp`), capped by the runner owner's policy |
| Asynchronous execution, bounded output, exit codes, cancellation, polling | S0/S2 (`get_execution` with `waitSeconds`, `get_execution_logs` by stream with `after`, `cancel_execution`), now with the execution's own output budget and `networkUsage` |
| State between executions | The workspace's files and `/tmp` (with `HOME`) live as long as its container: across executions and runner restarts |
| Python, Node.js, Rust and PHP with approved images | `deploy/sandbox-images`: one Dockerfile, four targets (`python:3.12-slim`, `node:22-slim`, `rust:1-slim-bookworm`, `php:8.3-cli` with Composer), each with the static helper; the runner refuses an image without `fullrepo-helper/1` (`image_unsupported`) and reports its profiles |
| Compiled programs without weakening isolation | `/workspace` and `/tmp` are `exec,nosuid,nodev` tmpfs; every other restriction (`--network=none`, read-only root, all capabilities dropped, `no-new-privileges`, UID 10001, seccomp, limits) is unchanged and still read back after creation; `nosuid` and `nodev` are now verified too |
| Diff, changed files, atomic commit | `get_workspace_changes` (added, modified, deleted against the base commit; unified diffs up to 160 KiB; links and special files listed as unsupported), `commit_workspace` (all changes or chosen files and folders) |
| Optimistic concurrency and S1 protections | `commit_workspace` calls the same function as the S1 commit API (`authoring::apply`, refactored out of the REST handler): permission, task branch, protected branch, expected parent (default: the workspace's base), path rules, repository rules including the secret scan, in one transaction; afterwards the base is the new commit. Human approval stays where it was: AI actors cannot approve or merge |
| No path traversal, symlink escape or cross-workspace access | `fullrepo-sandbox-helper` (new crate, static binary, replaces the Python helper): every path opened one component at a time with `O_NOFOLLOW` relative to the directory before it; walks never follow links; the working directory is entered the same way. Every request checks the workspace's user, repository and runner (S0/S2) |
| Dependency installation and network policy, denied by default | Containers never get a network interface. Network access needs three explicit opt-ins: the runner owner's `policy.network: registries` with `egress_hosts`, a workspace created with `network: registries`, and a command with `network: registries`. For that command the helper runs a `CONNECT` proxy on the container's loopback whose connections reach the runner as frames over the `docker exec` streams; the runner decides each one ([checks](RUNNERS.md#network-policy-and-dependency-installation)) |
| Bounded artifacts and logs | Output budget per execution (at most the owner's `log_bytes`, 1 MiB by default); artifacts up to 1 MiB (REST) or 128 KiB (MCP Base64); diffs up to 160 KiB; commits of files up to 1 MiB each, 1000 files, 32 MiB |
| MCP | Six new tools, three extended, 17 workspace tools (59 in total when runners are on); [contracts](#mcp-tool-contracts) |
| Runtime off | No route, table, tool or background work exists, tested again with the new routes and tools |

The S0/S2 infrastructure is reused: the same protocol (seven new tool names, a larger message limit of 4 MiB), the same
signed jobs, server handlers, runner and container setup. No new service: the proxy is the helper inside the workspace and
the egress decision is a module of the runner.

### Decisions

- **Server-side materialization over the runner protocol**, not a checkout on the runner: no repository credential leaves
  the server, and the runner needs no inbound access or new endpoint.
- **In-memory workspace with `exec`** instead of a quota'd volume: no volumes or host mounts, which the S2 container check
  forbids; the cost is memory (the workspace counts towards the memory limit) and loss on a host reboot.
- **Runner-mediated egress** instead of a proxy container or a container network: the workspace keeps `--network=none`
  (verified as before) and every decision is made by the owner's runner process, outside the sandbox.
- **TLS stays end to end**: the runner reads only the unencrypted ClientHello to check the server name and never
  terminates TLS, so the program validates the registry's certificate itself.
- **Ignore rules**: built-in defaults for dependency and build folders plus the repository's `.gitignore` and
  `.fullrepoignore`; a file the base commit has always counts, even inside an ignored folder.

## MCP tool contracts

All tools are listed only when runners are on. Every call goes through the REST handler, which checks the permission,
the workspace's user, repository and runner, and the task token's own workspaces. Hints: `readOnlyHint` for reads,
`destructiveHint` for `destroy_workspace` and `delete_workspace_file`.

| Tool | Permission | Arguments | Result | Refusals |
| --- | --- | --- | --- | --- |
| `create_workspace` | push | `repo`, `runnerId`, `ref?`, `profile?`, `ttlMinutes?` (1-240), `network?` (`none`, `registries`), `limits?` (`cpus`, `memoryMb`, `pids`, `diskMb`, `tmpMb`), `idempotencyKey?` | `{id, status, source: {ref, branch, commit, files, bytes}, limits, network, ...}`; `creating` while files are written | `runner_not_found`, `runner_offline`, `runner_paused`, `unknown_profile`, `network_policy_unsupported`, `ref_not_found`, `workspace_limit`, `repository_too_large` (in `error` of a `failed` workspace) |
| `get_workspace` | read | `repo`, `workspaceId` | Workspace with its last 10 executions | `workspace_not_found` |
| `list_workspace_files` | read | `repo`, `workspaceId`, `path?`, `depth?` (1-20), `limit?` (1-2000) | `{entries: [{path, type, size?, ignored?}], truncated}` | `symlink_refused`, `invalid_path` |
| `search_workspace` | read | `repo`, `workspaceId`, `query`, `regex?`, `ignoreCase?`, `path?`, `glob?`, `limit?` (1-500) | `{matches: [{path, line, text}], truncated, filesSearched}` | `invalid_query`, `invalid_glob`, `symlink_refused` |
| `read_workspace_file` | read | `repo`, `workspaceId`, `path`, `startLine?`, `endLine?`, `encoding?` (`text`, `base64`) | `{path, size, hash, binary, content, contentBase64?}` | `file_not_found`, `symlink_refused`, `invalid_path`, `file_too_large` |
| `edit_workspace_file` | push | `repo`, `workspaceId`, `path`, `edits: [{oldText, newText}]` (1-100), `expectedHash?` | `{path, hash, previousHash, size, edits}` | `edit_not_found`, `edit_ambiguous`, `conflict`, `binary_file` |
| `write_workspace_file` | push | `repo`, `workspaceId`, `path`, `content`, `expectedHash?` | `{path, hash, size, created}` | `conflict`, `symlink_refused`, `no_space` |
| `delete_workspace_file` | push | `repo`, `workspaceId`, `path`, `expectedHash?` | `{path, deleted, type}` | `file_not_found`, `conflict`, `invalid_path` (directory) |
| `start_execution` | push | `repo`, `workspaceId`, `command`, `workingDirectory?`, `env?`, `timeoutSeconds?` (1-600), `network?`, `maxOutputBytes?` (1024-1048576), `idempotencyKey?` | Execution `{id, status: running, workingDirectory, network, envNames, ...}` | `execution_running`, `execution_rate_limited`, `network_not_allowed`, `invalid_working_directory`, `invalid_request` (reserved or invalid `env` names: `FULLREPO_*`, proxy variables) |
| `get_execution` | read | `repo`, `executionId`, `waitSeconds?` (0-20) | `{status, exitCode, error, logTail, logBytes, logTruncated, networkUsage, ...}`; a working directory that is a link fails the execution with `invalid_working_directory` | `execution_not_found` |
| `get_execution_logs` | read | `repo`, `executionId`, `stream?`, `after?`, `limit?` | `{entries: [{seq, stream, text}], nextAfter, truncated}` | `execution_not_found` |
| `cancel_execution` | push | `repo`, `executionId` | Execution, `cancelled` | `execution_not_found` |
| `get_workspace_changes` | read | `repo`, `workspaceId`, `diff?`, `paths?` | `{base: {commit, branch}, counts, changes: [{path, status, size, hash}], unsupported, diffs?: {files, omitted}, truncated}` | `workspace_too_large`, `path_not_changed` |
| `commit_workspace` | push | `repo`, `workspaceId`, `message`, `branch?`, `expectedParentCommit?`, `paths?` | `{commit, branch, baseCommit, committed, skipped}` (HTTP 201) | `branch_head_mismatch` (with `currentHead`), `path_forbidden`, `rule_violation`, `task_branch_only`, `execution_running`, `unsupported_file`, `nothing_to_commit`, `path_not_changed`, `branch_required`, `file_too_large`, `too_many_changes`, `workspace_changed` |
| `destroy_workspace` | read | `repo`, `workspaceId` | Workspace, `destroyed` | `workspace_not_found` |

Arguments outside a tool's schema (an unknown `network`, a limit below its minimum, an `env` value that is not text)
are refused by MCP with JSON-RPC `-32602`, and by the REST handler with 400 when called directly. Usage guide:
[MCP.md](MCP.md#workspace-və-icra-s3-eksperimental); operation: [RUNNERS.md](RUNNERS.md).

## Real Linux acceptance

**Environment** (`frs3-20261212-d902`), set up like S2 on the same host: two new unprivileged OS users with their own
rootless Docker engines (user systemd services), PostgreSQL in a container with `--network none`, and every test
process inside that container's network namespace, which has only a loopback interface. The host's containers (64),
volumes (40), networks (36), images (108) and running services (30) were recorded first. The four sandbox images were
built **inside OS user A's rootless engine** and copied into B's (811 s), so their pulls and build cache disappeared with
that user; the host's engine was not used for them. Build: `rust:1-bookworm` container, as in S2.

One deliberate exception to the namespace isolation, for the network suite only: its runner process runs as OS user A in
the host's network namespace, as a real runner would, so that it can reach the registries. It reaches the isolated test
server through a Unix socket and a forwarder on the host's loopback; every outbound connection it makes is its own
egress decision, logged in the evidence.

### Acceptance items

| # | Item | Result | Test |
| --- | --- | --- | --- |
| 1 | Workspace from a repository commit | Passed: `source.commit` = the commit; every file written, a 2.5 MB file in parts, an empty file too | `develop_test_build_and_commit_in_python_node_rust_and_php`, `a_workspace_starts_from_a_commit_and_commits_through_every_rule` |
| 2 | Read and modify source files | Passed: list, search, read, edit with hash, write, delete | same |
| 3 | An intentionally failing test | Passed in all four languages: Python `unittest` exit 1, Node `node --test` exit 1, Rust `cargo test` exit 101, PHP exit 1 | `develop_...` |
| 4 | Actual stdout, stderr, exit code | Passed: each failure text found in the right stream (`stderr`: `AssertionError: -1 != 5`, `FAIL: add(2, 3) = -1`; `stdout`: `Expected values to be strictly equal`, ``assertion `left == right` failed``) | `develop_...` |
| 5 | Fix the source code | Passed: `edit_workspace_file` with the read hash | `develop_...` |
| 6 | Tests again, success | Passed: exit 0 in all four | `develop_...` |
| 7 | Approved dependencies under an explicit network policy | Passed: `pip install six==1.16.0` into a venv (2 connections, 40,733 bytes), `npm install is-number@7.0.0` (21,088 bytes), `cargo fetch` of `itoa` (39,893 bytes); afterwards the import, `require` and an offline build work **without** network, and `pypi.org` is unreachable | `dependencies_come_only_from_allowed_registries` |
| 8 | Build and run a compiled program | Passed: `cargo build` and `./target/debug/hello` print `Hello from a compiled program: 5`; `/workspace` mounted `nosuid,nodev`, not `noexec` | `develop_...`, network suite (offline build with a fetched dependency) |
| 9 | Inspect changes, commit atomically | Passed: `get_workspace_changes` shows only the fix (`__pycache__`, `target/`, `.venv` ignored; `Cargo.lock` counted), with a diff; `commit_workspace` creates one commit with the base as parent | `develop_...`, `a_workspace_starts_...` |
| 10 | Stale parent, protected path, secret scan | Passed: `branch_head_mismatch` after the branch moved, `path_forbidden` for a read-only path rule (`infra/`), `rule_violation` for an AWS key, also `rule_violation` for the reviewed `main` branch and `task_branch_only` for a task token; nothing committed in each case, the secret never echoed or audited | `a_workspace_starts_...` |
| 11 | Cancellation, timeout, limits, isolation | Passed: cancellation, timeout (`timed_out`), memory (exit 137 at 3 GB in 2 GB), output budget (2048 bytes kept), processes and disk (S2 suite again); links never followed by any tool, the working directory or search; a link is deleted, not its target; another workspace sees none of the files | `workspace_files_never_lead_outside_and_workspaces_stay_apart`, `the_sandbox_holds` |
| 12 | Unauthorized and cross-user operations | Passed: another user with full repository rights gets `workspace_not_found` for every new tool; a task token sees only its own workspaces; two OS users stay apart (S2 suite again) | `a_workspace_starts_...`, `another_user_gets_nothing...`, `linux_acceptance_with_runner_processes_of_two_os_users` |
| 13 | Destroy and verify cleanup | Passed: after each destroy no sandbox of the runner is left on the engine; teardown left the host identical | all container tests, teardown |
| 14 | Runtime-disabled mode | Passed: no new tool listed, calls refused (`-32602`), all new routes `404`; REST contract suite with runners off: 254 passed, 0 runner tables | `the_feature_is_off_by_default`, contract suite |

### Egress verification

Run inside a `registries` workspace against the real runner (evidence: [05-network.txt](../deploy/s3-acceptance/evidence/05-network.txt));
the deterministic cases also as runner unit tests (`egress::tests`).

| Check | Result |
| --- | --- |
| Unauthorized hosts | `example.com`, `localtest.me`, a redirect's `codeload.github.com`: refused, no connection |
| Unauthorized ports | `pypi.org:22`, `:80`, `:8443`: refused; plain HTTP to the proxy: `405` |
| Address literals, IPv4-mapped IPv6 | `[::ffff:127.0.0.1]`, `[::1]`, `127.0.0.1`, `169.254.169.254`, `10.0.0.1`, the host's own address: refused before resolving anything |
| Private, link-local, loopback destinations behind an allowed name | `*.nip.io` names resolving to `127.0.0.1`, `10.0.0.1`, `169.254.169.254`, `172.17.0.1` (Docker bridge): refused, `resolves to a non-public address`; unit tests add IPv4-mapped answers (`::ffff:169.254.169.254`), ULA, 6to4/Teredo, shared space |
| The runner host's own services | A public name resolving to the host's own address (`178.18.254.121.nip.io`): refused, `resolves to an address of this runner host`; direct sockets to the host's ports 22 and 443 and to the Docker bridge: no route |
| DNS rebinding | One resolution per connection, connecting to the address that was checked. Live with `rbndr.us`: 12 attempts, all answered `127.0.0.1` by the host's resolver and refused; **the alternate public answer was not observed live** (resolver caching), so the alternation is covered by the unit test: public, then private answer for the same name, the second refused |
| Redirects | GitHub's API answered with a redirect to `codeload.github.com`; the follow-up `CONNECT` was refused (not listed) |
| TLS hostname | The ClientHello's server name must be the `CONNECT` host before anything connects: `example.com` inside a tunnel to `pypi.org`, a handshake without a server name and plain HTTP over 443 were refused with no remote connection. TLS is end to end: `pypi.org` validated with its own certificate; `8.8.8.8.nip.io` (allowed, public, a server whose certificate is not for that name) was connected and the client refused its certificate (`certificate verify failed`) |
| Byte budget | Runner restarted with 2,000,000 bytes: a numpy download stopped at 1,988,380 forwarded bytes, the command failed, `stopped: the execution used its 2000000 bytes` |
| Bypassing the mechanism | No interface besides loopback: direct TCP (`1.1.1.1:443`), UDP (`8.8.8.8:53`), DNS and raw sockets fail; between network commands no proxy exists; frames written straight into the bridge's pipe (`127.0.0.1:22`, `example.com:443`) were decided by the runner and refused |
| Unrelated production services | Not reachable: every connection made in the whole run went to a listed host at a public address that is not the host's own (asserted for each `connected to` line); refused targets were refused before any connection, so no request reached another service |

## Test results

Code under test: `93d7daf` for the first run, then the fixes below; the final code is `955bcc9`. Runner and helper unit
tests on macOS: 18 and 9 passed; server unit tests 104 passed; `clippy -D warnings` and `fmt` clean.

### First run results

Kept as they happened ([01-first-run.txt](../deploy/s3-acceptance/evidence/01-first-run.txt),
[03-first-run-failures.txt](../deploy/s3-acceptance/evidence/03-first-run-failures.txt)):

| Suite | Result | Cause |
| --- | --- | --- |
| Whole Rust workspace, non-ignored | All binaries passed except 2 | `workspaces`: one new S3 test made a blocking HTTP call on the async test runtime and timed out (test defect, `c6f1d95`). `postgres`: the load-sensitive timing test, below |
| REST contract suite (S0/S1), runners off | **254 passed**, migration 15, 0 runner tables | Includes the 8 S1 authoring tests against the refactored commit path |
| Container suite | 5 passed, 3 failed | Two test errors (an expected size of 33 for a 32-byte file whose expected hash was right; a working directory checked at `start_execution` although the runner checks it when the command starts); the third test failed because the first two left sandboxes behind and the strict runner correctly refused that engine. Fixed in `ebb9897`, with a guard that removes a failed test's sandboxes |
| Rerun of the non-container `workspaces` tests (`ebb9897`) | 14 passed, 1 failed | **An implementation defect**: MCP argument validation refused every `env` and `limits` object with `-32602` (it only knew one older object shape). REST accepted them, so only MCP clients were affected. Fixed in `955bcc9` |
| Network suite on `ebb9897` | Stopped before it ran far | It uses `env`, so it would have hit the same defect; its runner process and sandbox were stopped and removed |

### Final results

| Suite | Code | Result |
| --- | --- | --- |
| Non-container `workspaces` tests | `955bcc9` | **15 passed**, 0 failed |
| Container suite (S0, S2, S3: 8 tests) | `ebb9897` | **8 passed**, 0 failed |
| Two OS users (S2) | `ebb9897` | **1 passed** |
| Runner over HTTPS (S2) | `ebb9897` | **1 passed** |
| Network and egress | `955bcc9` | **1 passed** |
| Rollback: S3 with runners on prepares the database, the previous release (`a19498f`) runs on it and passes the contract suite, S3 starts again | `955bcc9` | Contract suite on the previous release **254 passed**; S3 started again (`200`) |

The container, OS-user and HTTPS suites ran on `ebb9897`; the only later change (`955bcc9`) is MCP validation of object
arguments, which none of those tests uses.

### Timing test under load (documented separately, not weakened)

`postgres::full_twenty_thousand_file_snapshots_and_missing_negotiation` asserts < 2 s for a 20,000-file push on a debug
build. It failed in the first run at a host load average of about 19 on 8 CPUs, as in S2. S3 does not touch the push
path. Not rerun in this phase; it needs a quiet host or CI.

### Time spent (reported, not extended)

| Step | Duration |
| --- | --- |
| Building the four sandbox images in the rootless engine and copying them | 811 s |
| Full workspace build (debug, release, test binaries) | about 30 min first, 15 min after the egress change |
| Test-only rebuilds | about 12 min each, two of them |
| Container suite | 415 s |

## Remaining limitations

- **Not deployed, not merged, not pushed**; runners off. No CI: container and acceptance tests run by hand on a prepared
  host.
- **Workspace in memory**: the workspace and `/tmp` count towards the memory limit and are lost when the runner host
  reboots; no quota'd persistent volume.
- **No long-running services** (servers in the workspace that outlive one execution) and no `SandboxProvider` trait: one
  Docker provider.
- **Single server instance**, one owner per runner host, shared kernel (S2 limitations unchanged).
- **Egress originates from the runner host's network**; an allowed name is trusted to be the registry (the server name
  check stops other sites behind it, not a compromised registry). Composer was not exercised end to end (its hosts are in
  `REGISTRY_HOSTS`, not in the test policy).
- **Probes depend on public services**: `nip.io` and `rbndr.us` for DNS answers, GitHub for the redirect; the rebinding
  alternation was only observed in the unit test.
- **Commit limits**: files up to 1 MiB each, 1000 files, 32 MiB per workspace commit; exec bits are not stored (FullRepo
  snapshots keep content only); symbolic links are never committed.
- **Environment values** are not stored, but output that prints them is (pattern-based redaction only).
- **Load-sensitive timing test** (above); Podman and other distributions untested.

## Documentation

- [RUNNERS.md](RUNNERS.md): approved images, exec-capable workspace, network policy and every egress check, workspaces
  from a repository, new policy fields.
- [MCP.md](MCP.md): the workspace tools and a typical flow.
- [AI-CODING-PLAN.md](AI-CODING-PLAN.md): S3 status.
- `deploy/sandbox-images`: Dockerfile and `build.sh`; `deploy/s3-acceptance`: `images.sh`, evidence;
  `deploy/s2-acceptance/run-tests.sh`: `network` mode.

## Commits

Branch `feat/s3-workspaces`, based on `a19498f` (S2 closure on `main`); not merged, not pushed.

| Commit | Content |
| --- | --- |
| `7605e81` | Helper crate, runner (exec workspace, egress bridge, file tools, profiles), server (workspaces from a commit, file tools, changes, commit through `authoring::apply`, execution options), MCP tools, images, acceptance additions |
| `93d7daf` | Egress: TLS server name before connecting, the runner host's own addresses refused, one resolution per connection, budget counts forwarded bytes; acceptance probes |
| `c6f1d95` | Test fix: HTTP setup off the async runtime |
| `393cda9` | Acceptance: test-only rebuild picks the binary, not its `.d` file |
| `ebb9897` | Test fixes: expected size, working-directory check at the runner, sandbox cleanup guard |
| `955bcc9` | MCP: `env` and `limits` objects pass argument validation |
| the commit with this report | Report, evidence, threat model, runner and MCP documentation, plan |
