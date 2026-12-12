# S3.1 deployment and rollback plan (prepared, not executed)

Status 2026-12-12: **executed** (record below); S3.1 is accepted on macOS and Linux. Nothing is deployed or merged. Execute only after the owner approves; the next milestone
is real ChatGPT Plus usage through FullRepo MCP and the native agent on the owner's Mac.

## What changes in production

Production runs S1 (`010c3e4`) with runners **off**. S2 and S3 were never deployed, so deploying S3.1 brings S2 + S3 +
S3.1 together. Only the native path is switched on; sandbox runners stay unused, because no sandbox runner is enrolled.

| Item | Change |
| --- | --- |
| Code | `main` after merging `feat/s3.1-native-agent` (commit decided at approval) |
| Database | No numbered migration. With runners on, the idempotent `runners/schema.sql` creates the six runner tables and the S3/S3.1 columns. An S1 image keeps working on that database (verified for S2 in its rollback test; S3.1 only adds columns and the `interrupted` status) |
| Configuration (`/srv/fullrepo/.env`) | `FULLREPO_RUNNERS_ENABLED=true`, `FULLREPO_RUNNERS_SIGNING_KEY=<openssl rand -base64 32, kept secret>`, `FULLREPO_RUNNERS_NATIVE_ENABLED=true`. Optional: `FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE` (default 30) |
| Reverse proxy | Must pass the WebSocket upgrade on `/runner/v1` to the server, and `POST /runner/v1/enroll`. Check before and after: see step 6 |
| Keycloak | No change. `fr agent setup` uses the same `fullrepo-cli` device flow as `fr login` |
| MCP | 62 tools instead of 42 when runners are on. Clients must refresh their tool list |

## Deploy (S1 convention: build on the host, back up, switch only the `server` service)

1. **Space**: the host was at 92 % disk use. Check `df -h` first; the build needs a few GB. No global prune.
2. **Build** while the old server runs: `git archive <commit>` into `/srv/fullrepo/src.<commit>`, then
   `docker build -f deploy/Dockerfile.server -t fullrepo:<commit> .`
3. **Tag the rollback image**: `docker tag fullrepo:latest fullrepo:prev`. Record its ID; today it is `570f5370349f` = `010c3e4`.
4. **Backup** as in S1: stop `server`, then `pg_dump -Fc` and the blob archive into `backups/fullrepo-<UTC>-pre-<commit>/`
   with `SHA256SUMS`. Expect about 4 minutes of downtime.
5. **Configure and switch**: add the three variables to `.env`, run `docker tag fullrepo:<commit> fullrepo:latest`, then
   `docker compose up -d --no-deps --no-build --force-recreate server`.
6. **Check**:
   - Docker health is `healthy` with 0 restarts, and the logs have no error lines.
   - `GET /healthz` returns 200; anonymous `GET /api/auth/self` and `POST /mcp` return 401.
   - `GET /api/runners` returns 401 anonymously (route present).
   - `curl -i -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' https://fullrepo.iso.com.az/runner/v1`
     returns `101 Switching Protocols`, not the web UI's HTML.
   - The runner tables exist.
   - Every other container on the host is unchanged.

## Install and connect the native agent on the Mac

```sh
cd ~/IdeaProjects/FullRepo/cli
cargo build --release -p fullrepo-cli                    # the fr binary
install -m 0755 target/release/fr ~/.local/bin/fr        # or any directory on PATH
fr --version

cd <your project checkout>                                # a FullRepo checkout of the repository
fr agent setup --server https://fullrepo.iso.com.az      # browser sign-in (SSO); adds this Mac for this repository
fr agent share --allow-exec                               # files plus native commands; add --allow-pty for terminals
fr agent start
fr agent status                                           # running, project listed with exec on
fr agent autostart on                                     # optional: start at login
```

Commands run as your macOS account with all its permissions ([NATIVE-AGENT.md](NATIVE-AGENT.md)). For the ChatGPT test,
share only the project you test with. Do not share your home directory (`fr agent share` refuses it anyway).

## Refresh the ChatGPT MCP integration

The connector itself (URL `https://fullrepo.iso.com.az/mcp`, Keycloak OAuth client with PKCE and the `mcp:tools` scope)
stays as it is. After the deploy:

1. In ChatGPT, open the FullRepo connector's settings, refresh its actions, or remove it and add it again with the same
   URL. Then sign in again if asked.
2. Check that the new tools are listed: `list_runners`, `create_workspace`, `start_execution`, `send_execution_input`,
   `read_execution_output`, `read_workspace_file_range` (62 tools in total).
3. If the old list persists, start a new conversation; cached tool lists belong to a conversation.

## Acceptance with ChatGPT Plus (next milestone)

In one conversation, with the Mac agent running:

1. "List my runners for `<repo>`": the Mac appears as `kind: native`, online, with the project.
2. Open a session on the project, read and search a file, and make a small edit with `edit_workspace_file`. The change
   appears on disk.
3. Run the project's tests with `start_execution` and follow them with `get_execution` (`waitSeconds` ≤ 20, within
   ChatGPT's tool timeout). Read the logs with the cursor.
4. Large data: have it fetch a large local or remote JSON with `curl … | jq` (or Python) and report only the result.
   Then read part of the saved file with `read_workspace_file_range`.
5. A long command (a dev server or `sleep 120`): poll it, then `cancel_execution`.
6. Optional with `--allow-pty`: an interactive prompt answered with `send_execution_input`.
7. `get_workspace_changes`, then `commit_workspace` to a new branch through the usual rules, and `destroy_workspace`.
   The files stay.
8. On the Mac: `fr agent end-sessions` while a command runs. ChatGPT then sees `cancelled`.

Record per step: tool calls, results, timing, and any client-side refusal or timeout.

## Rollback

From lightest to heaviest:

| Situation | Action | Effect |
| --- | --- | --- |
| Stop native use only | `.env`: `FULLREPO_RUNNERS_NATIVE_ENABLED=false`, then recreate `server` | Sessions refused (`native_disabled`); existing ones can still be ended. Code stays |
| Stop all runner features | `.env`: `FULLREPO_RUNNERS_ENABLED=false`, then recreate `server` | No runner routes, tools or background work. Tables stay, unused |
| Return to S1 | `docker tag fullrepo:prev fullrepo:latest` (check the ID), then recreate `server`, then remove the three variables | S1 on the same database. The runner tables stay and are ignored |
| Data damaged (not expected: no migration) | Stop `server`, restore `database.dump` and `blobs.tar.gz` from step 4, start | Writes after the backup are lost |

On the Mac:

1. `fr agent stop` and `fr agent autostart off`.
2. Revoke the device: `DELETE /api/runners/{id}` as the owner (signed in through SSO).
3. Delete `~/.fullrepo-agent`.

Shared project files are never deleted by any of these steps.

## Open before approval

- Linux native acceptance passed on `lifehub` (7/7 and 9/9, [S3.1 report](AI-CODING-S3.1-REPORT.md#linux)).
- The S3 sandbox container suites should rerun with the next Linux acceptance (S3.1 touched the shared heartbeat code).

## Deployment record (2026-12-12)

| Item | Result |
| --- | --- |
| Deployed | `6d087bf` (merge of `feat/s3.1-native-agent` into `main`, pushed `679a38c..6d087bf`, no force; frontend branches `feat/modern-ui`, `feat/workbench-design` not included). Image `fullrepo:6d087bf` = `latest` = `f77448cb0176` |
| Before | Disk 50 % (195 GB free), 11 GB memory available, load 15 to 53 from other projects' workloads on the host (FullRepo idle). FullRepo healthy; previous backup verified (`sha256sum -c`); rollback images present |
| Proxy | Caddy v2.7.6 (`reverse_proxy fullrepo-server:8081`, unchanged). After enabling: `/runner/v1` answers `101 Switching Protocols` and the server's protocol 1 challenge |
| Backup | Online, database first (`pg_dump -Fc`, 45 table sections), then blobs (20,934 files): `backups/fullrepo-20261212T173041Z-pre-6d087bf`, `SHA256SUMS` OK |
| Configuration | `compose.yaml`: three runner variables with defaults that keep them off; `.env` (0600): enabled, signing key (generated on the host, never shown), native enabled. Copies `compose.yaml.pre-6d087bf`, `.env.pre-6d087bf` |
| Sequence | Image switch with runners off: S1 behaviour checked (`/healthz`, `/login` 200; anonymous API and MCP 401; runner routes 404; migration 15; no runner tables). Then runners on: six runner tables, status constraint `…_s31`, `/api/runners` 401. Then native on |
| Downtime | 18.3 s + 17.1 s + 20.2 s = **55.6 s** over three controlled restarts (S1: 3 min 36 s) |
| After | Healthy, 0 restarts, no error lines (one warning: the first runner schema creation took 1.6 s). All other containers on the host unchanged (name, image, ID, state); only `fullrepo-server` has a new container |
| MCP | `tools/list` with a temporary AI token: **62 tools**, every native tool present; the token was deleted afterwards |
| Test project | Repository `native-agent-test` (private, empty); folder `~/FullRepoNativeTest/native-agent-test` (only a README) shared with commands and terminals; nothing else shared |
| Mac | `fr` release build of `6d087bf` in `~/.local/bin` (old binaries kept as `*.20261202`); device `rnr_0JWRN790J6TEEXB8MWMEW2W7A6` enrolled through the device sign-in, connected, `backend:native`, `restriction:none` |
| Rollback | Ready: `fullrepo:prev` = `570f5370349f` (`010c3e4`, S1), `fullrepo:ed24115` = `3b7838fa1608`; backup above; flag-off steps in [Rollback](#rollback) |

Next: the owner's ChatGPT Plus acceptance, [AI-CODING-S3.1-CHATGPT-ACCEPTANCE.md](AI-CODING-S3.1-CHATGPT-ACCEPTANCE.md).
