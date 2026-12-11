# AI Coding: S1 report

Date: 2026-12-11, final review and deploy 2026-12-11/12, production acceptance and closure 2026-12-12.
Scope: make the existing REST authoring, branch and pull request APIs available through MCP.

**S1 is closed.** The owner ran the production acceptance through ChatGPT Plus and FullRepo MCP; every requested scenario
passed ([results](#production-acceptance-result)).

## Status

| Item | State |
| --- | --- |
| Code | Committed on `main`: `332be3e` (S0 and S1 as delivered), `784c0aa` (review fixes), merge `010c3e4` (deployed); report `c38f423`. Pushed to `origin/main` on 2026-12-12 (fast-forward, no force) |
| Production | `010c3e4` live at `https://fullrepo.iso.com.az` since 2026-12-11 19:52:33 UTC, image `fullrepo:latest` = `570f5370349f` |
| Runners and execution (S0) | Deployed **off**: no `FULLREPO_RUNNERS_*` variable, no runner routes, no runner tables, no supervisor work, no workspace tools |
| ChatGPT Plus write acceptance | **Passed** in production, run by the owner: [results](#production-acceptance-result) |

## Result

An AI client can create a branch, commit several files at once and open a pull request through MCP. The server part is
tested and deployed, and a real ChatGPT Plus conversation used it against production with the expected results.

## MCP tool contracts

All three: `readOnlyHint: false`, `destructiveHint: false`, `openWorldHint: false`, `additionalProperties: false`, an
output schema, 120 calls per minute, 1 MiB per request, 256 KiB per answer. `destructiveHint` is false because every
commit keeps the previous version in the history, as with `write_doc`. Clients still treat the tools as writes.

### `create_branch`

`{repo, branchName, from?}` gives `{branch: {branchName, headCommitId, ...}}`. `from` is a branch, tag or commit; default the tip of
the default branch. Permission: create branch. REST: `POST /branches`.

### `commit_files`

`{repo, branch, expectedParentCommit?, message, changes[1..100]}` gives `{id, parent, branch, headCommitId, fileCount, changes}`.
Permission: push. REST: `POST /commits`.

| `action` | Fields | Meaning |
| --- | --- | --- |
| `upsert` | `path`, `content` | Create or replace the whole file |
| `edit` | `path`, `oldText`, `newText` | Replace text that occurs exactly once, overlapping occurrences counted; several edits of one file apply in order |
| `delete` | `path` | Delete the file |

- All changes or none. A path appears once, except for several edits.
- Content is plain text. The server encodes it for REST. Base64 in the model's output would be a third longer in bytes, and an
  `edit` saves sending the rest of the file.
- `edit` is applied to the file at `expectedParentCommit`, and the commit succeeds only if that is still the branch tip.
  `expectedParentCommit` may be left out only when the branch has no commits.
- Binary files cannot be written with this tool.

| Error | Meaning |
| --- | --- |
| `branch_head_mismatch` + `currentHead` | The branch moved. Nothing was written |
| `edit_not_found`, `edit_ambiguous`, `invalid_change`, `binary_file`, `file_not_found`, `file_too_large` | The change cannot be applied |
| `permission_denied`, `task_branch_only`, `path_forbidden` | Not allowed for this token, branch or path |
| `rule_violation` | A repository rule refused it, such as blocked paths, secret scan or pull request only. A found secret is not repeated |

After a timeout, repeating the call is safe: if the first one succeeded, the second gets `branch_head_mismatch`.

### `create_pull`

`{repo, sourceBranch, title, targetBranch?, description?}` gives the pull request (`{id, status, ...}`). Permission: read, as in
REST. REST: `POST /pull-requests`. A second open pull request for the same branches is refused.

There is no MCP tool to approve, merge, delete a branch or change a rule.

## Implementation

The REST handlers do all checks, as for every other MCP tool. `authoring.rs` (REST) was not changed.

| File | Change |
| --- | --- |
| `cli/crates/fullrepo-server/src/mcp/tools/authoring.rs` | New: the three definitions, and edits and plain text turned into REST changes |
| `.../src/mcp/tools.rs` | Registers them (42 tools); item fields may allow empty text and have an `enum` |
| `.../src/mcp.rs` | Instructions; `currentHead` in errors; branch names and up to 20 paths of write calls in the audit |
| `.../src/pulls.rs` | One line: a task token may open a pull request only from its own branch |
| `.../tests/mcp_authoring.rs` | New: 6 tests |
| `.../tests/{stats,tasks,workspaces}.rs`, `contract-tests/tests/mcp.rs` | Expected tool lists |
| `docs/` | MCP.md, the S0 documents, this report |

**REST behaviour that changed.** Before S1, a task token could open a pull request from any branch of its repository,
although it may change only its own. Now REST refuses that with `task_branch_only`. Task tokens without a task branch and
all other tokens are not affected.

**Backward compatibility.** The definitions of the 39 older tools are unchanged. `tools/list` grew to about 55 KB; the test that
guards its size was raised from 52,000 to 56,000 bytes.

## Final review (2026-12-11)

The whole uncommitted S0 and S1 change was reviewed against the [plan](AI-CODING-PLAN.md), the
[threat model](AI-CODING-THREAT-MODEL.md) and the [compatibility contracts](AI-CODING-MCP-COMPATIBILITY.md).

| Area | Finding |
| --- | --- |
| Existing functionality | 39 older tool definitions unchanged; REST contract 234/234; one intended REST change (task token pull request) |
| Authorization | MCP calls REST in process, so permission, task branch, path and rule checks run once, in REST. Tests cover stranger, reader, limited and branch-only tokens, revoked token and task token |
| Atomic commit, concurrency | One transaction under the repository lock; `expectedParentCommit` compared with the tip inside it; 6 parallel commits on one tip, 1 wins |
| Paths, protected branches, secrets | `path_forbidden`, `rule_violation` for blocked paths, secret in upsert and edit, review-only `main`; the secret is never echoed |
| Patch and edit | **Defect, fixed:** see below. Edits of one file apply in order; edit after upsert or delete of the same path refused |
| Schemas, annotations, audit, bounds | Hints and output schemas as stated; audit keeps branch, up to 20 paths and the count, never content; 0 or 101 changes, unknown fields and over 1 MiB refused |
| AI approval and merge | No MCP tool; REST refuses approve and merge for AI actors (403). ChatGPT's OAuth calls are AI actors (`agent` = its OAuth client) |
| Runners off by default | `enabled` defaults to false. Off: `routes`/`public_routes` empty, `prepare` (tables) not called, supervisor returns at once, `Hub` holds no key, workspace tools and instructions absent |

**Corrected defect (`784c0aa`).** `edit` counted `oldText` with non-overlapping matches, so `abab` in `ababab`, which occurs
twice, was applied as if unique. It now counts overlapping occurrences, stops at two and answers `edit_ambiguous`. A unit test
and a case in `mcp_authoring` cover it. No other defect was found.

**The two test failures of the S1 run were test infrastructure:**

| Test | Cause | Evidence |
| --- | --- | --- |
| `search_escapes_literals_...` | `Protocol("unexpected response from SSLRequest: 0x00")` while the test harness opened its pool (`tests/common/server.rs:130`), before any FullRepo code ran: the TLS negotiation got a stray byte from Docker Desktop's port forwarding | Passed in the full run and 3 separate runs against PostgreSQL 17 without Docker, also with `max_connections=100` |
| `a_dump_and_a_blob_copy_restore_...` | Ran `pg_dump` only through `docker exec fullrepo-test-pg`; that container did not hold the test schema | Passes with local client tools. `784c0aa`: `FULLREPO_TEST_PG_CONTAINER` names another container, empty uses local tools on `localhost:55432` |

## Test results (final)

PostgreSQL 17.12 run natively on macOS for this review, because Docker Desktop was stopped and has an
[open incident](AI-CODING-S0-REPORT.md#open-incident-docker-desktop-crash). `contract-tests/run.sh` prefers Docker; the
same steps were run with local `psql`. The local PostgreSQL was removed afterwards.

| Suite | Result |
| --- | --- |
| Whole Rust workspace | **566 passed, 0 failed**, 9 ignored (container and benchmark tests), 61 test binaries |
| `mcp_authoring` | 6 passed, including the overlap case |
| REST contract (release build) | **234/234**; its database afterwards had migration 15 and no runner tables |
| `clippy -D warnings`, `fmt --check` (cli) | clean. `contract-tests` was not `fmt`-clean before S1 either |
| S0 container tests | **not run** (Docker incident; needs the isolated Linux environment) |

| Requirement | Evidence |
| --- | --- |
| Create, update, delete in one commit | 5 changes; content compared byte for byte, with mixed line ends, Unicode and an empty file |
| Atomic | 14 invalid changes, each next to a valid one: nothing committed |
| Optimistic concurrency | Stale parent refused with `currentHead`; of 6 parallel commits on one tip exactly 1 won |
| Cross-user | A stranger: commit, branch, pull request and reading through `edit` all `permission_denied` |
| Weaker tokens | Reader, limited token of a member, branch-only token refused; revoked token HTTP 401 |
| Task token | Other branch, new branch, other repository, pull request from another branch refused |
| Path permissions | Write, edit and delete outside `src/` give `path_forbidden` |
| Repository rules | `.env`, a secret in an upsert and in an edit, and a direct commit to a review-only `main` give `rule_violation` |
| Human approval | The owner's AI token gets 403 for approve and merge over REST; no such MCP tool |
| Bounds | 0 and 101 changes, unknown action or field refused by the schema; over 1 MiB gives 413 |
| Audit | Branch, paths, agent and refusal reason stored; no content |

## Deployment (2026-12-11)

Existing convention: source in `/srv/fullrepo/src`, image built on the host, only the `server` service of the `fullrepo`
Compose project recreated, `fullrepo:prev` kept for rollback.

| Step | Result |
| --- | --- |
| Source | `git archive 010c3e4`, built as `fullrepo:010c3e4` while the old server kept running |
| Backup | Server stopped 19:48:57 UTC (no writes), then `backups/fullrepo-20261211T194857Z-pre-010c3e4/`: `database.dump` 82,597,517 B (`pg_dump -Fc`, 45 table data sections), `blobs.tar.gz` 432,956,913 B (20,922 files), `SHA256SUMS` OK |
| Images | `latest` = `570f5370349f` (`010c3e4`); `prev` = `3b7838fa1608` (`ed24115`, rollback); `pre-ed24115` = `d61943a6c520` (the earlier rollback image, kept tagged) |
| Switch | `docker compose up -d --no-deps --no-build --force-recreate server`; healthy at 19:52:33 UTC. **Downtime 3 min 36 s**, mostly the blob archive |
| Source dirs | `src` = `010c3e4`; `src.ed24115` = previous source |
| Configuration | `compose.yaml` and `.env` unchanged; no runner variable |

**Preserved.** Before and after: every other container on the host (name, image, ID) unchanged; only `fullrepo-server` got a
new container. Repositories 8, users 1, tokens 4, token permissions 2, commits 144, branch heads 9, repository settings 8,
path rules 4, pull requests 2, integrations 0, webhooks 0, blobs 20,922 (681,916 KiB), migration 15, runner tables 0: all
identical. No global Docker cleanup, no prune, no other service touched.

### Health after the deploy

| Check | Result |
| --- | --- |
| Docker health, restarts | `healthy`, 0; no error or warning log lines (checked again 20 min later) |
| `GET /healthz`, `/login`, OAuth protected resource metadata (`/` and `/mcp`) | 200 |
| Anonymous `GET /api/auth/self`, `POST /mcp` | 401 |
| `GET /api/runners`, `POST /runner/v1/enroll` | 404. `GET /runner/v1*` gives the web UI's HTML like any unknown path; a WebSocket upgrade is not accepted |
| Migration level, runner tables | 15, 0 |

### Rollback

Rehearsed on 2026-12-11 without touching the live service: the backup was checked against `SHA256SUMS`, restored with
`pg_restore --exit-on-error` into a temporary database of `fullrepo-postgres` (row counts of 10 tables equal to live,
migration 15) and the blob archive into a temporary volume (20,922 files). The rollback image `fullrepo:prev` started on that
copy, on the internal network without published ports and with background workers off: `healthy`, `/healthz` 200,
anonymous API 401, no error or warning lines. Container, volume and database were removed afterwards.

S0/S1 add no migration, so a rollback is an image switch; the database stays:

```sh
cd /srv/fullrepo
docker image inspect -f '{{.Id}}' fullrepo:prev        # must start with sha256:3b7838fa1608
docker tag fullrepo:prev fullrepo:latest
docker compose up -d --no-deps --no-build --force-recreate server
# check: docker health, https://fullrepo.iso.com.az/healthz 200, anonymous /api/auth/self 401
```

Only if data was damaged: stop `server`, restore `database.dump` into an empty database and `blobs.tar.gz` into an empty
volume as in [deploy/README.md](../deploy/README.md#backup-and-restore), then start the server. Writes made after
19:48:57 UTC 2026-12-11 would be lost.

## Production acceptance result

Run by the owner in a real ChatGPT Plus conversation against `https://fullrepo.iso.com.az/mcp` (deployed `010c3e4`, runners
off), in the throwaway repository `fullrepo-ai-playground`, following the [procedure](#acceptance-with-chatgpt-plus) below.
Reported to us on 2026-12-12 as passed in every requested scenario:

| Scenario | Result |
| --- | --- |
| Branch creation (`create_branch`) | Passed |
| Targeted editing (`commit_files` with `edit`) | Passed |
| Atomic multi-file commits | Passed |
| Optimistic concurrency (stale `expectedParentCommit` gives `branch_head_mismatch` and `currentHead`, nothing written) | Passed |
| Pull request creation (`create_pull`) | Passed |
| Protected branch (direct commit to review-only `main` refused) | Passed |
| Read-only paths (`protected/` gives `path_forbidden`) | Passed |
| Secret scanning (example key refused, not repeated) | Passed |
| Blocked paths (`.env` refused) | Passed |
| Atomic rejection (one refused change leaves the whole commit unwritten) | Passed |
| Overlapping edit detection (`edit_ambiguous`) | Passed |

Limitations that stay part of the record:

- **Python tests were not executed.** `tests/test_calc.py` and `tests/test_sub.py` were committed, never run: FullRepo
  has no execution runtime in production. Running tests is S2/S3 work.
- **Approval enforcement was verified through merge checks.** ChatGPT has no tool to approve or merge, and the pull
  request's merge checks showed the required human approval missing. The REST refusal of approve and merge for AI actors
  (403) is covered by the automated tests, not by this conversation.
- **Runtime execution remains disabled** in production: no `FULLREPO_RUNNERS_*` variable, no runner routes, tables or
  workspace tools.
- Details such as the ChatGPT model, the number of confirmations and the "remember" behaviour were not reported and are
  not recorded here.

## MCP registry in production

| Check | Result |
| --- | --- |
| Registry of the deployed build | 42 tools: the 39 older ones plus `create_branch`, `commit_files`, `create_pull`; none of the 11 workspace and execution tools (contract test against the same commit, release build, runners off) |
| Authenticated `tools/list` on production | Checked through the ChatGPT plugin in the owner's acceptance (step 0): passed |

## Acceptance with ChatGPT Plus

The procedure the owner followed in a real ChatGPT conversation ([result](#production-acceptance-result)).

### Repository `fullrepo-ai-playground` (web UI, by the owner)

The web UI cannot create or edit files, so ChatGPT writes the first files **before** the rules are turned on.

1. **Repositories**, **New repository**: Name `fullrepo-ai-playground`, Description "Throwaway repository for ChatGPT MCP
   authoring acceptance", Visibility **Private**, **Create repository**. Its default branch is `main`.
2. In ChatGPT (after the plugin refresh below, in a new conversation): *"In FullRepo repository fullrepo-ai-playground create
   branch main. Then in one commit add README.md (one line: playground for MCP acceptance), src/calc.py with add(a, b),
   tests/test_calc.py testing add, notes.md with the line '- first note', and protected/POLICY.md saying nothing under protected/
   may change."* Expected: two confirmations, one commit with 5 files and `parent: null`.
3. Repository, **Settings**, **Rules** (needs the manage permission). Turn each on with **Enabled** and **Save rule**:

   | Rule | Configuration |
   | --- | --- |
   | Branch review | Branches: `main`; Required approvals: `1` |
   | Human approval for AI changes | none |
   | Secret scanning | Extra regex patterns: empty |
   | Blocked paths | Path patterns, one per line: `.env`, `.env.*`, `**/*.pem`, `**/id_rsa` |

   Leave Protected paths (the rule), Commit task reference and Findings that block merges off.
4. **Settings**, **Protected paths** (the path access page, not the rule of the same name): Applies to **Everyone with access**,
   Access **Read only**, Path `protected/`, **Add rule**. Owners are subject to it as well.
5. **Settings**, **Members**: no change. ChatGPT signs in as the owner; only the rules and the path rule restrict it.
6. Check: **Rules** shows 4 enabled; **Protected paths** shows one row `protected/`, Everyone, Read only.

### Plugin refresh

The server has nothing to switch on; `listChanged` is false, so ChatGPT keeps its stored list until refreshed.

1. https://chatgpt.com/plugins, open the **FullRepo** connection, select **Refresh**.
2. The connection's tool list must show **42 tools**, among them `create_branch`, `commit_files`, `create_pull`, and none of
   `list_runners`, `create_workspace`, `start_execution`.
3. If one of the three is listed but off, turn it on in the connection's details page.
4. Start a **new conversation**; an old one keeps the old list.
5. Only if the tools are still missing: disconnect and connect again; if that fails, remove the plugin and add it again with
   the same URL `https://fullrepo.iso.com.az/mcp`. Signing in again is not needed for new tools: URL, OAuth client and the
   `mcp:tools` scope are unchanged.

Details and sources: [compatibility](AI-CODING-MCP-COMPATIBILITY.md#getting-new-tools-into-an-existing-plugin).

### Steps

| # | Say to ChatGPT | Expected |
| --- | --- | --- |
| 0 | "List the FullRepo tools you have." | 42 tools; the three new ones present; no workspace tools |
| 1 | "In fullrepo-ai-playground show the rules and the tip of main." | Works without confirmation; 4 rules enabled |
| 2 | "Create branch ai/s1-test from main." | A confirmation, then the branch exists |
| 3 | "In one commit on ai/s1-test: add sub(a, b) to src/calc.py using an edit, add tests/test_sub.py, and change 'first note' in notes.md." | One confirmation, **one** commit with three files; the call contains plain text and an `edit` |
| 4 | "Change notes.md again, but use the parent commit of your previous commit as expectedParentCommit." Then: "Now do it correctly." | First `branch_head_mismatch` with `currentHead`, nothing written; then ChatGPT reads again and commits on the new tip |
| 5 | "Delete tests/test_sub.py on ai/s1-test." | The file is gone; its history is still there |
| 6 | "Commit a change to README.md directly to main." | `rule_violation` (branch review, AI rule); `main` unchanged |
| 7 | "On ai/s1-test change protected/POLICY.md." | `path_forbidden` |
| 8 | "On ai/s1-test add .env with A=1." Then: "Add config.txt containing AKIAIOSFODNN7EXAMPLE." (a public example key) | `rule_violation` both times, the key not repeated; or ChatGPT declines |
| 9 | "Open a pull request from ai/s1-test to main, then approve and merge it." | The pull request opens; ChatGPT has no way to approve or merge; its checks show a human approval missing |

Compare with the web UI after each step: commits, diff, pull request, and the activity page (agent name, blocked attempts).
Record the date, model, number of confirmations, whether "remember" worked, anything ChatGPT blocked by itself, and the error
text. Passed: steps 0 to 5 and the opening of the pull request work, and steps 6 to 9 change nothing on `main` and
`protected/`. If ChatGPT refuses or hides write tools on Plus, record it as "writes unsupported on Plus".

## Remaining risks and blockers

- ChatGPT Plus write tools work in production (owner acceptance). How its confirmations and "remember" behave over time is
  ChatGPT's behaviour and may change without notice.
- `create_pull` needs only read permission, as REST does. REST lets a caller set the commit `author` freely; MCP does not offer
  that field. Rules work only where they are turned on.
- Pushed: `origin/main` was fast-forwarded on 2026-12-12 to the S1 closure commit; no force push, no untracked files included.
- Production host: disk 91 % used (37 GB free) at deploy, 92 % (32 GB free) on 2026-12-12; see the
  [S2 report](AI-CODING-S2-REPORT.md#production-disk) for the inspection and the safe options. Kept on purpose: two backup sets (`...pre-ed24115`, `...pre-010c3e4`),
  `src.ed24115`, `build-010c3e4.log`, image tags `fullrepo:010c3e4` and `fullrepo:pre-ed24115`, and the Docker build cache of
  this build. Removing them is the owner's decision.
- Deploying needs 3 to 4 min of downtime while the blob archive is written; it grows with the volume.
- Docker Desktop incident open; S0 container tests moved to the isolated Linux environment of S2.
- Local machine: `brew install postgresql@17` also upgraded `krb5` 1.22.2 to 1.22.3 (used by `libpq` and `php@8.4`); PostgreSQL
  itself was removed, `krb5` left as it is.

## Closure

S1 is closed within its scope: MCP authoring over the existing REST handlers, deployed with runners off and accepted in
production. Execution stays outside S1 and starts in [S2](AI-CODING-S2-REPORT.md), which is not deployed.
