# O2/O3 — Bulk workspace file operations: report

Date: 2026-12-14. Branch `feat/o2-o3-bulk-files` (from `main` at `abe2719`, O1 = 0.6.0 in production). Not merged,
pushed or deployed. Inputs: [O0-ARCHITECTURE-AUDIT.md](O0-ARCHITECTURE-AUDIT.md) §3.5–3.6 and
[OPTIMIZATION-ROADMAP.md](OPTIMIZATION-ROADMAP.md) "O2/3". Evidence: [o2o3-evidence/](o2o3-evidence/).

## 1. Result

- **`read_workspace_files`** reads up to 20 workspace files in **one call**: whole files, line ranges or (native) byte
  ranges. It supports `knownHash`, gives per-file status and errors, and has a total byte budget with explicit
  truncation.
- **`apply_workspace_changes`** creates, writes, edits, patches, deletes and moves up to 50 files in **one call and
  one write confirmation**.
  - Everything is checked before anything changes.
  - Each file is then changed only if it still has the hash just checked.
  - The answer states exactly what was applied. It is **not atomic**, and says so (`"atomic": false`).
- Measured on the local stack with the real agent, for 10 and 20 files (read all, then change one line in each):
  - **calls 2N → 2**;
  - **write confirmations N → 1**;
  - **5–15× faster reads, 1.7–3× faster writes** (ranges over three runs);
  - 10–15 % fewer total bytes.
- **Agent change only for `move`**: a new optional capability, `fs.move`. Everything else uses runner operations that
  agents and sandbox runners have had since S3/S3.1, so older agents keep working. A move on an agent without
  `fs.move` is refused with `runner_unsupported`. There is no weaker fallback.

## 2. Architecture decisions

```
read_workspace_files ─► bulk::read ─┬─ usable(Read)                     (same as read_workspace_file)
                                    ├─ fs.hash      (items with knownHash; unchanged ones are never read)
                                    ├─ fs.read_many (whole files / line ranges; existing, ≤ 1 MiB per file)
                                    └─ fs.read_range per byte-range item (native only, existing)

apply_workspace_changes ─► bulk::apply
   1. check_changes      shape, paths, ≤ 50 ops, ≤ 1 MiB content, one op per file (case-insensitive, no nesting)
   2. usable(Push) · device flags (native project write) · capability fs.move if any move
   3. idempotency replay (key given)
   4. preflight          fs.hash of every path + fs.read_many of every edited/patched file; plan every op in memory
                         (edits via the shared apply_edits, patches via patch::apply); any refusal ⇒ answer, no change
   5. dryRun ⇒ answer    (status validated, plannedHash per op)
   6. apply in order     fs.write / fs.delete / fs.move, each with expected_sha256 = the hash from step 4
                         (create: "" = must not exist); first failure stops; timeout ⇒ read-only verification
```

| Decision | Why |
| --- | --- |
| Two new tools; the 7 single-file tools unchanged | Additive (catalogue 74 → 76); clients keep the old ones |
| Built on existing runner ops: `fs.read_many`, `fs.hash`, `fs.read_range`, `fs.write`, `fs.delete` | No new filesystem abstraction. The compare-and-swap is the one `write_workspace_file` already uses (`expected_sha256`, `""` for create) |
| Preflight = one `fs.hash` + one `fs.read_many` | Every hash, edit and patch is decided on one snapshot before the first change. A file changed between the two reads is refused (`conflict`) instead of mixing versions |
| Writes stay one runner job per file | No agent change for writes. A per-file job is the unit whose outcome is known, which is what exact partial-failure reporting needs |
| No rollback | A rollback is itself a set of writes that can fail. It could also overwrite changes the user made after the failure. The answer gives `previousHash` per operation instead, so a caller can restore deliberately |
| `move` = new capability `fs.move`, not create + delete | Copy-then-delete loses permission bits, is not atomic per file, is limited to text ≤ 256 KiB, and is silently weaker. The task forbids that |
| Strict unified-diff applier (`runners/workspaces/patch.rs`) | No patch-apply code existed (only diff rendering). No fuzz and no whitespace tolerance. A hunk applies at its line or at exactly one other place; otherwise the patch is refused |
| `edit` semantics shared with `edit_workspace_file` (`apply_edits` extracted) | One definition of "oldText occurs exactly once" |
| Idempotency table `fullrepo_workspace_changes` | Same pattern as executions and batches. It stores paths, hashes and statuses, never content. It follows `retention-days` and is deleted with the workspace |
| Results: HTTP 200 with `status`; MCP `isError: true` unless `applied`/`validated` | MCP drops error bodies (`Failure` keeps code and message only). A refusal or partial failure must still show every operation |
| Whole call bounded to 26 s | It stays inside the 30 s MCP call timeout, so the answer, including a partial one, always arrives |
| Read rendering reuses `files_text` (`read_files`) | Content arrives as plain text, without JSON escaping |

## 3. Tool schemas (as implemented)

### `read_workspace_files` (readOnlyHint: true, permission `canRead`)

```jsonc
// input
{ "repo": "…", "workspaceId": "wsp_…",
  "files": [ // 1–20
    { "path": "src/a.py",                       // whole file
      "startLine": 10, "endLine": 40,           // or a line range (1-based, inclusive)
      "offset": 0, "length": 65536,             // or, native sessions only, a byte range (length ≤ 131072)
      "knownHash": "<sha256>" } ],              // optional: unchanged, no content, if the file still has it
  "maxBytes": 100000 }                          // 1000 … response limit − 4096
// output
{ "workspaceId": "wsp_…", "bytes": 1234, "truncated": false, "omitted": [],
  "files": [
    { "path": "src/a.py", "status": "ok", "hash": "…", "size": 27, "startLine": 1, "endLine": 2, "totalLines": 2, "content": "…" },
    { "path": "big.log", "status": "ok", "offset": 0, "length": 20, "size": 200000, "eof": false, "encoding": "text", "hash": "<whole file>", "content": "…" },
    { "path": "b.py", "status": "unchanged", "hash": "…" },
    { "path": "c.py", "status": "error", "error": "file_not_found", "message": "…" },
    { "path": "img.png", "status": "ok", "binary": true, "hash": "…", "size": 9000 },
    { "path": "d.py", "status": "omitted" } ] }
```

- Item errors:
  - `file_not_found`, `symlink_refused`, `not_a_file`/`invalid_path`, `file_too_large` (whole/line reads of files
    over 1 MiB);
  - `not_native` (byte range in a sandbox). The other items still come.
- Budget:
  - content stops at `maxBytes`, cut at a whole line;
  - the cut item has `truncated: true` and its real `endLine`;
  - later items are `omitted` (also listed in `omitted`) and the answer keeps request order;
  - a byte range is shortened to the budget left (`truncated: true`).

### `apply_workspace_changes` (readOnlyHint: false, destructiveHint: true, permission `canPush`)

```jsonc
// input
{ "repo": "…", "workspaceId": "wsp_…",
  "operations": [ // 1–50, applied in this order
    { "op": "create", "path": "new.py", "content": "…" },                    // must not exist
    { "op": "write",  "path": "a.py",   "content": "…", "expectedHash": "…" }, // replace; hash required
    { "op": "edit",   "path": "b.py",   "edits": [{"oldText":"…","newText":"…"}], "expectedHash": "…" }, // hash optional
    { "op": "patch",  "path": "c.py",   "patch": "@@ -1,2 +1,2 @@\n…", "expectedHash": "…" },          // hash optional
    { "op": "delete", "path": "d.py",   "expectedHash": "…" },                // hash required
    { "op": "move",   "path": "e.sh",   "to": "bin/e.sh", "expectedHash": "…" } ], // never replaces; fs.move
  "dryRun": false,
  "idempotencyKey": "…" }                                                     // optional, 1–100 chars
// output
{ "workspaceId": "wsp_…", "dryRun": false, "atomic": false,
  "status": "applied",          // validated | refused | applied | partial | failed | unknown
  "message": "All 6 operations were applied",
  "summary": {"created":1,"modified":3,"deleted":1,"moved":1,"applied":6,"failed":0,"unknown":0,"notApplied":0},
  "operations": [
    { "index": 0, "op": "write", "path": "a.py", "status": "applied", "previousHash": "…", "hash": "…", "size": 9, "created": false },
    { "index": 1, "op": "write", "path": "b.py", "status": "failed", "error": "conflict", "message": "…", "previousHash": "…", "plannedHash": "…" },
    { "index": 2, "op": "delete", "path": "c.py", "status": "not_applied", "previousHash": "…", "plannedHash": null } ],
  "idempotencyKey": "…", "replayed": true }   // replayed only on a repeat
```

**Field meanings:**
- `hash` is always what the file has after this call.
- `plannedHash` is what it would have. It is kept when the operation was not applied, and on a dry run.
- `previousHash` is the hash the operation was checked against, so a caller can restore deliberately.

**Request-level refusals** (an MCP error; nothing changed):

| Code | Cause |
| --- | --- |
| `invalid_request` | Shape, sizes, missing `expectedHash` for write/delete/move, field not used by the op |
| `invalid_path` | Bad path |
| `conflicting_operations` | Two operations on one file, also by case or as a move destination; a file inside another's path |
| `not_authorized` | Native project shared read-only, also for a dry run |
| `runner_unsupported` | Move without `fs.move` |
| `idempotency_key_reused` | Same key with different operations |
| `request_in_progress` | The first request with this key is still being applied |
| `workspace_not_found`, `workspace_not_ready`, `runner_offline` | As for the single-file tools |

## 4. Security and consistency guarantees

| Property | How |
| --- | --- |
| No broader rights than the single-file tools | The same `usable(Access::Read/Push)` route checks: repository permission, workspace owner, task-token ownership, runner still allowed for the repository, workspace ready, runner online. The native project `write` flag is checked by the server before anything (dry run included) and again by the agent on every write |
| Paths | `check_path` on every path and destination (no absolute paths, `..`, `.`, empty parts, backslashes or control characters). The agent opens each component with `O_NOFOLLOW` (`fsops::Root`). A link anywhere on the path is refused (tested for a link file and a linked folder, for read and write), and nothing outside the share is read or written (tested) |
| No silent overwrite | `create` sends `expected_sha256: ""`, so an existing file is refused, also one created between check and write. `write`, `delete` and `move` need `expectedHash`. `edit` and `patch` are anchored on content and written with the hash they were computed from. `move` renames with `RENAME_NOREPLACE` (`renameatx_np`/`renameat2`), so an existing destination is never replaced, even one that appears after the check |
| Concurrent modification | Per-file compare-and-swap at the moment of each operation. A file changed after the check is refused (`conflict`), the request stops there, and the user's content is kept (tested: mid-request through the runner, and between a dry run and the apply on a real directory). See §4.1 for the exact limits against external editors and processes |
| Contradictions | One operation per file, compared without case (macOS volumes are usually case-insensitive), and no file inside another operation's path. Refused before the workspace is looked at |
| Validation before mutation | Every refusal (hash, existence, type, link, edit not found or ambiguous, patch not applying, result > 256 KiB, binary) is found in the preflight. Then nothing is changed (tested by comparing the full file set before and after) |
| Bounded | Reads: ≤ 20 items, content ≤ `maxBytes` (≤ response limit − 4096), ranges ≤ 128 KiB. Writes: ≤ 50 operations, ≤ 256 KiB per file, ≤ 1 MiB content/edits/patches per request, ≤ 100 edits per operation. Time ≤ 26 s per call |
| No content kept | Idempotency rows and audit store paths, hashes, statuses and counts only (§4.2) |

### 4.2 Audit record (for the future O13 history view)

Every non-dry-run `apply_workspace_changes`, refused or applied, writes one audit event `workspace.files.apply`.
Repeats with a stored answer and dry runs write none. The event holds:

| Column / field | Content |
| --- | --- |
| `repository_id` | The repository |
| `target`, `details.workspaceId` | The workspace |
| `user_id`, actor | The caller, as for every audit event |
| `details.requestId` | `wch_…`. The same id is in the answer (`requestId`) and, with a key, in the idempotency row |
| `details.status` | `refused`, `applied`, `partial`, `failed` or `unknown` |
| `details.durationMs` | Server time of the request |
| `details.idempotent` | Whether a key was given. The key itself is not stored |
| `details.summary` | Created, modified, deleted and moved; applied, failed, unknown and notApplied |
| `details.operations[]` | `index`, `op`, `path`, `to`, `status`, `error` (code only), `previousHash`, `hash` |

It never contains content, edits, patches, runner messages or credentials, and the usual credential redaction of the
audit writer applies. The per-call `mcp.call` row also gains `operations` (a count) next to its `durationMs`. Tested:
`o3_changes_are_checked_together_applied_in_order_and_reported` checks the fields and that no content, patch or key
reaches the audit.

### 4.1 What the guarantees mean against external editors and processes (final review)

FullRepo cannot lock a user's files: editors and other processes on the device use no lock FullRepo knows of. The
guarantee is therefore **compare-and-swap per file at the moment of each operation**, not mutual exclusion and not
atomicity. Precisely:

| Situation | Result |
| --- | --- |
| A file changes **between the read and the request**: its hash differs from `expectedHash`, or from the hash read in the preflight for edit/patch | Refused in the preflight; nothing in the request is applied |
| A file changes **between the preflight and its own operation** (an earlier operation of the same request is still running) | The agent's check before the write sees the new hash: `failed` with `conflict`; that file and every later operation are untouched; earlier ones stay applied |
| A file changes **during the agent's own check-then-write** | Not detected. The agent hashes the file, writes the new content to a temporary file and renames it over the name; these are separate system calls (about 1 ms for small files, longer for 256 KiB on slow disks). An editor that saves in that window (in place, or by its own rename) loses that save. `delete` has the same window between its hash and `unlink`. This is the same window as `write_workspace_file`/`delete_workspace_file` since S3 |
| `create` racing another creator of the same path | The other file is overwritten only if it appears inside the same window; otherwise `conflict` (`""` expected) |
| `move` racing a creator of the destination | Never overwritten: the rename itself refuses an existing destination (`RENAME_NOREPLACE`/`RENAME_EXCL`), with no window |
| `move` racing an edit of the source | The edited file is moved, edits included. No content is lost, but the moved file may differ from `expectedHash` |
| Two `apply_workspace_changes` requests on the same files | Each operation is compare-and-swap, so the second sees the first's hashes and is refused; requests are not serialised against each other |

**Metadata:**
- `write`, `edit` and `patch` replace the file's inode, like the single-file tools. The permission bits are kept. Owner
  (the device account), extended attributes, ACLs and hard links are **not** kept.
- `move` is one `rename` of the same inode. Content, permissions, owner, timestamps, extended attributes and ACLs are
  all kept (the permission bits are tested on macOS and Linux).
- A move across file systems, or onto one without no-replace renames, is refused with `move_unsupported`; it never
  copies.

**Not atomic** across files, in any case.

## 5. Partial failure semantics

- **Not atomic.**
  - The operations run in order and the first failure stops the request.
  - Nothing is rolled back and nothing is retried.
- **Per operation:**

  | Status | Meaning |
  | --- | --- |
  | `applied` | Done; `hash` is the file's hash |
  | `failed` | The runner refused it. Its check runs before it changes anything, so the file is unchanged |
  | `unknown` | No answer, and the file does not (yet) show the change, or could not be checked: read it before changing it again |
  | `not_applied` | Not sent |
  | `refused` / `valid` | Preflight results: nothing was sent |

- **No answer from the runner** (`runner_timeout`, e.g. the agent disconnected or stalled):
  - The server reads the file's hash once (`fs.hash`, read-only).
  - It reports `applied` with `verified: true` only if the file shows the planned result. In every other case it
    reports `unknown` with `verified: false`.
  - A file still showing its old hash is also `unknown`. *(Final-review fix: this earlier build reported it as
    `not_applied`.)* The reason: an agent that accepted the job finishes it even after the server stopped waiting. Its
    compare-and-swap still holds while the file is unchanged, so the change may land later. The message says so. It
    can never overwrite a newer edit.
  - The operation is **never sent again**. The agent also refuses a job it has already seen. Tested: made exactly once,
    also after a replay; not made and not resent in the stalled case.
- **Server restart during a request:**
  - Operations not yet sent are never sent.
  - The idempotency row stays `applying`: a repeat within 10 min gets `request_in_progress`, later `status: unknown`.
  - Without a key, the client gets a transport error. Repeating it is safe: applied files have new hashes, so their
    operations are refused.
- **Agent restart or disconnect during a request:**
  - The current operation ends as above (`unknown` or a verified `applied`).
  - An agent that is offline when an operation is sent gives `failed` (`runner_offline`; nothing was sent).
- **Overall status:**

  | Status | Meaning |
  | --- | --- |
  | `applied` | All operations were applied |
  | `partial` | Some were applied |
  | `failed` | None were applied, and the stopping operation definitely changed nothing |
  | `unknown` | None definitely applied, and one is unknown |
  | `refused` | Preflight refusal |

  `message` states the stopping operation and the counts.
- **Repeats:**
  - A repeat with the same `idempotencyKey` returns the stored answer (`replayed: true`) and changes nothing.
  - If the server stopped while applying, a repeat within 10 min gets `request_in_progress`. After that it gets
    `status: unknown` with every operation `unknown`. Nothing is re-applied.
  - Without a key, a repeat is still safe: create finds the file, and write, delete and move find a new hash, so the
    repeat is `refused` without changes. It just doesn't return the first answer.

## 6. Agent protocol and compatibility

- **Runner protocol** stays `PROTOCOL = 1`. `tool::ALL`, which every runner must have, is unchanged.
- **New optional capability `fs.move`** (`tool::NATIVE`):
  - New native agents advertise it, and handle it as a file tool that needs the project `write` flag.
  - The server reads the runner's capability list. Without `fs.move`, a request with a move is refused as a whole:
    `409 runner_unsupported`, "Nothing was changed; without move, use create and delete".
- **Compatibility matrix:**

  | Runner | read_workspace_files | apply (create/write/edit/patch/delete) | apply (move) |
  | --- | --- | --- | --- |
  | Native agent from this branch | yes, incl. byte ranges | yes | yes |
  | Native agent 0.3.x–0.6.0 | yes, incl. byte ranges | yes | `runner_unsupported` |
  | Sandbox runner (helper `fullrepo-helper/1`) | yes, byte ranges `not_native` | yes | `runner_unsupported` |

- **Sandbox images are unchanged.** The helper inside them is version-pinned, so a move in sandboxes needs a helper
  version bump and new images. That is out of scope here.
- **Server compatibility:**
  - The two tools and the table are additive. An older server ignores the table.
  - A new agent with an older server: `fs.move` is just an unused capability string.

## 7. Focused test results

Run locally against a disposable PostgreSQL 16 container on 127.0.0.1:55432 (removed afterwards). Logs:
[o2o3-evidence/sandbox-tests.log](o2o3-evidence/sandbox-tests.log),
[o2o3-evidence/native-tests.log](o2o3-evidence/native-tests.log).

| Suite | Result |
| --- | --- |
| `fullrepo-sandbox-helper` (incl. new `a_move_checks_the_hash_never_replaces_and_never_follows_links`) | 11 passed |
| `fullrepo-runner --lib` | 24 passed |
| `fullrepo-server --lib` (incl. 2 patch and 1 request-check unit tests) | 113 passed, 1 ignored (needs `REPLAY_REPO`) |
| `--test workspaces` (3 new + updated catalogue test) | 33 passed, 11 ignored (need a container engine with the S3 images, or the acceptance hosts) |
| `--test native` (real agent code, real directories; 2 new) | 12 passed. The two browser tests skip themselves (no Playwright Chromium here) |
| `--test mcp`, `--test mcp_authoring` | 7, 6 passed |
| `cargo clippy -p fullrepo-server -p fullrepo-runner --tests`, helper `--features helper --tests` | no warnings |

| Requested scenario | Where | Result |
| --- | --- | --- |
| Reading ten files in one call | `o2_ten_files_and_partial_reads_come_in_one_call` (sandbox path); `o3_native_bulk_files_on_a_real_directory` (native) | pass |
| Mixed existing and missing files | `o2_ten_files…`: missing → `file_not_found`, others `ok` | pass |
| Partial reads and response limits | `o2_ten_files…`: line range, `knownHash` → `unchanged`, budget cut at a whole line + `omitted`, 21 items and `maxBytes` 10 refused; native byte range of a 200 KB file with whole-file hash | pass |
| Creating and modifying multiple files | `o3_changes_are_checked_together…` (create ×2, write, edit, patch, delete); native (create, write, edit, patch, delete, move) | pass |
| Hash mismatch without unintended changes | `o3_changes…` step 1: full file set identical afterwards | pass |
| Dry run without mutation | `o3_changes…` step 2 (`plannedHash` equals the later real hash); native dry run | pass |
| Delete and rename | `o3_changes…` (delete); native: move keeps the content and the `0755` bit; move onto an existing file → `already_exists`, file untouched | pass |
| Path traversal and symlink protection | native: link file and linked folder refused for read and write, outside directory untouched, `../escape.txt` → `invalid_path`; unit: move through a linked folder refused | pass |
| Concurrent user modification | `o3_a_concurrent_change…`: the runner reports another party's edit right after op 1, op 2 → `conflict`, op 3 `not_applied`, user content kept. Native: file edited on disk between dry run and apply → `refused` | pass |
| Partial failure and safe recovery | the concurrent test above; native: a folder without write permission → `applied`/`failed`/`not_applied` on disk exactly as reported; unanswered write → verified `applied`, never resent | pass |
| Duplicate request handling | `o3_changes…` step 4: replay returns the first answer, no runner write; key reused with other ops → `idempotency_key_reused`; keyless repeat → `refused`; replay after the timeout case → no second write | pass |
| Unauthorized workspace access | another user with full repository rights → `workspace_not_found` for both tools, nothing changed; read-only native share → `not_authorized` (dry run too), read still allowed | pass |
| Compatibility with single-file tools | `read_workspace_file` hash = bulk hash; `edit_workspace_file` with the bulk result hash; bulk `knownHash` after a single edit → `unchanged`; all existing workspace/native tests unchanged and green | pass |

**Environments not available here** (stated, not assumed):
- **Real sandbox containers.** There is no container engine with the S3 images on this machine. Sandbox behaviour was
  tested through the protocol-level in-memory runner. The server path is identical, and the helper's `fs.*`
  operations are the ones unit-tested in `fsops`.
- **Linux devices.** Final review: the helper's unit tests, the move test included, passed on the Linux host (Ubuntu
  24.04, kernel 6.8, ext4, `renameat2` with `RENAME_NOREPLACE`): 11/11, run as a cross-built binary in a run-ID
  directory on the shared host, removed afterwards. A full Linux agent session was not run. File systems without
  no-replace renames answer `move_unsupported`.
- **An actual 0.6.0 agent binary was not run.** The refusal depends only on the advertised capability list, which
  0.6.0 does not include. It is tested with a runner that does not advertise `fs.move`.
- **Real ChatGPT.** Confirmation counts below are derived from tool annotations; ChatGPT was not run.

## 8. Efficiency benchmark (local, controlled)

**Stack:**
- the in-process server from this branch (debug build) over HTTP;
- the private PostgreSQL;
- the **real native agent code** on a real directory, on the same MacBook.

**Workload:**
- N files of 1.6 KB;
- **read** every file, then **change one line** in each with the hashes just read;
- correctness means every read content and every resulting first line matches;
- 5 runs per variant; medians.
- Source: `o2_o3_benchmark_single_file_tools_against_bulk_tools` in `tests/native.rs`.
- Raw results: [o2o3-evidence/benchmark.json](o2o3-evidence/benchmark.json).

**Measured, final run:**

| N | Variant | MCP calls (read + write) | Write calls = confirmations | Read req / resp bytes | Write req / resp bytes | Read median | Write median | Correct |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 10 | single-file tools (`read_workspace_file`, `edit_workspace_file`) | 10 + 10 | 10 | 2,090 / 25,740 | 3,770 / 5,220 | 144.8 ms | 214.7 ms | 5/5 |
| 10 | bulk (`read_workspace_files`, `apply_workspace_changes`) | **1 + 1** | **1** | 411 / 24,445 | 2,229 / 5,858 | **24.1 ms** | **129.6 ms** | 5/5 |
| 20 | single-file tools | 20 + 20 | 20 | 4,190 / 53,900 | 7,610 / 10,460 | 400.7 ms | 569.4 ms | 5/5 |
| 20 | bulk | **1 + 1** | **1** | 631 / 51,055 | 4,299 / 11,078 | **29.2 ms** | **219.7 ms** | 5/5 |

**Variability.** Medians from three complete benchmark runs on the final code paths:

| Variant | Range |
| --- | --- |
| 10 files, single | reads 145–224 ms, writes 215–375 ms |
| 10 files, bulk | reads 24–27 ms, writes 120–130 ms |
| 20 files, single | reads 401–423 ms, writes 569–646 ms |
| 20 files, bulk | reads 28–32 ms, writes 220–237 ms |

**Reading the numbers:**
- **Calls:** 2N → 2. **Confirmations** (write calls): N → 1.
- **Bytes:** content dominates, so read responses are only about 5 % smaller.
  - Both variants carry the content twice: plain text plus `structuredContent`. That is an O11 topic.
  - Bulk write *responses* are 6–12 % **larger** than N single answers. Each operation reports `previousHash`, `hash`,
    `size` and its status, plus a summary.
  - Requests are much smaller (no repeated envelopes), so read + write together is **10 % (N=10) to 15 % (N=20)
    fewer bytes**.
  - An earlier build that also repeated `plannedHash` on applied operations sent 7,518 / 14,398 response bytes. It was
    trimmed, and the table above is after the trim.
- **Time:**
  - Bulk reads are one runner job (`fs.read_many`) instead of N.
  - Bulk writes still do one runner write per file, about 10 ms each locally. The gain there is N − 1 fewer MCP round
    trips and one shared preflight.
  - On the local stack the time saved is a few hundred ms. In a real client the turns dominate (next point).
- **Catalogue:** `tools/list` grows from 74 to 76 tools. The two new definitions are **5,097 bytes**, and the list is
  now 103,504 bytes (measured).
- **Estimate, not measured:**
  - O0 measured about 9 s of ChatGPT turn latency per tool call.
  - Reading and editing 10 files then drops from about 20 turns (≈ 3 min) to 2 turns (≈ 18 s).
  - Write confirmations drop from 10 to 1, read confirmations stay 0 (`readOnlyHint`), assuming the client confirms
    each non-read-only call as observed in O0.
  - O12-lite must confirm this in a real chat.

## 9. Migration and release requirements

1. **Server** (needed for both tools):
   - Deploy as usual, with a backup first as for O1.
   - The schema change is additive: `CREATE TABLE IF NOT EXISTS fullrepo_workspace_changes`, plus two indexes. It is
     applied at start-up by `runners::prepare`.
   - Rollback to 0.6.0 is safe, because the old server ignores the table.
   - Suggested version 0.7.0. It is **not bumped on this branch**, pending your approval.
   - Smoke check: `tools/list` has 76 tools when runners are enabled.
2. **Native agent (`fr`)**: needed **only for `move`**.
   - Release it with the server or after it. Devices update with `fr self-update` and a restart.
   - Without the update, everything except `move` works, and `move` gets a clear `runner_unsupported`.
3. **Sandbox images**: no change.
4. **Web UI**: no change.
5. **MCP clients**: no action. ChatGPT connectors refresh the tool list on reconnect.
6. **Docs updated:**
   - `docs/MCP.md`: tool rows;
   - `docs/RUNNERS.md`: the "Bulk file operations (O2/O3)" section;
   - `docs/NATIVE-AGENT.md`: the files step and the agent requirement for move.

## 10. Remaining limitations

- **Not atomic, no rollback.** This is by design (§2). `previousHash` per operation lets a caller restore.
- **Per-file check-then-act window** (§4.1). On the device, the hash check and the `rename`/`unlink` are separate
  system calls, as in the single-file tools: a save by another process inside that window (about a millisecond) can
  be lost. Moves never overwrite.
- **An unanswered operation that did not land is `unknown`, not `not_applied`.** The agent may still finish it
  (§5): read the file before changing it again.
- **Text only for content.** `create`, `write`, `edit` and `patch` take UTF-8 without NUL, up to 256 KiB per file, like
  `write_workspace_file`. Binary files can be read (`binary: true`, use `read_workspace_file` base64), moved and
  deleted, but not written.
- **No directories, links or modes.** Directories and links cannot be deleted (use `delete_workspace_file` or a
  command). Permission bits cannot be changed.
- **Leftover folders.** A failed `create` or `write` may leave the empty folders it created on the way (the helper
  creates parents before its hash check).
- **Permission error code.** A permission error on the device is reported as `invalid_path` with the message
  "Permission denied". This is the existing helper classification, unchanged here.
- **Line ranges read whole files.** A line range is read through `fs.read_many`, so the whole file (≤ 1 MiB) moves from
  the device to the server. Only the selected lines go to the client. Byte ranges stay native-only (existing
  semantics), and their text is redacted like `read_workspace_file_range`.
- **Strict patches.** One file per operation, no fuzz, no whitespace tolerance. The `---`/`+++` headers are ignored:
  creating, deleting or renaming through diff headers is not supported (use `create`, `delete`, `move`).
- **Path rules apply at commit.** Task-token writable paths and protected paths are enforced at `commit_workspace`, as
  for the single-file tools. They are not enforced on workspace writes.
- **Idempotency.** A request without `idempotencyKey` is replay-safe but does not return the first answer. A key is
  scoped to the workspace.
- **Response size.** Content is still sent twice (text plus `structuredContent`); see O11.

## 11. Changed files and commits

| Commit | Content |
| --- | --- |
| `00f380a` | Agent: `fs.move` in `fsops` (+ unit test), `tool::MOVE` in `tool::NATIVE`, native dispatch with the `write` flag |
| `9e06091` | Server: `runners/workspaces/bulk.rs` (new), `runners/workspaces/patch.rs` (new), `source::read_each`, shared `apply_edits`, routes `/files/read` and `/files/apply`, error codes `already_exists`/`move_unsupported`, table + retention, MCP tools, validator support for arrays in array items, `files_text` for workspaces, `isError` for refused/partial |
| `9b44c24` | Tests: 3 sandbox-path tests + in-memory runner hooks; 2 native tests (acceptance, benchmark); catalogue 74 → 76 |
| `0b9cbda` | Docs: `MCP.md`, `RUNNERS.md`, `NATIVE-AGENT.md` |
| this commit | This report and `o2o3-evidence/` |

**Cleanup:**
- The disposable PostgreSQL container (`fullrepo-o2o3-test-pg`, label `com.fullrepo.run=o2o3`) and the `postgres:16`
  image pulled for it were removed after the runs.
- Test projects lived in temporary directories that the tests delete.
- No real project file was modified by any test.

## 12. Final review and release (2026-12-14, 0.7.0)

### Final review: findings and fixes

| Area | Finding | Action |
| --- | --- | --- |
| Expected hashes and concurrent modification | The guarantee is per-file compare-and-swap. There is a check-then-act window inside the agent's write and delete, the same as the single-file tools since S3. Moves never overwrite | Documented precisely in §4.1; no code change |
| Idempotency and uncertain writes | **Fixed.** After a timeout, a file still showing its old hash was reported `not_applied (verified)`. But an agent that accepted the job may still finish it, so that state is now `unknown` (`verified: false`); only a visible result is `applied (verified)`. Nothing is ever resent. Server restart: the idempotency row reports `request_in_progress`, then `unknown`. Agent disconnect: `unknown`, or `failed` with `runner_offline` before sending | `c398d8c`, test `o3_a_concurrent_change…` (stalled write) |
| Move safety | An existing destination (file, link, dangling link) is refused by the kernel (`RENAME_NOREPLACE`/`RENAME_EXCL`). Links in either path are refused. The inode is kept, so mode, owner, timestamps, xattrs and ACLs are kept. Moves across file systems are refused, never copied. The project `write` flag is checked by the server and the agent. **Linux verified**: helper tests 11/11 on the Linux host (Ubuntu 24.04, kernel 6.8, ext4) | Documented; no code change |
| Capability negotiation | `fs.move` is optional and not in `tool::ALL`. The capability list is refreshed on every agent connect. A stale entry would give `unsupported_tool`, which becomes `failed`, never a silent no-op. Production confirms that the 0.3.0 device has `fs.read_many`/`fs.read_range` and lacks `fs.move` | No change |
| Audit for O13 | **Fixed.** The event held only counts. It now has request ID, workspace, repository, status, duration, summary, and per operation the type, paths, status, error code and hashes. Contents, edits, patches, messages, credentials and keys are kept out | `c398d8c`, §4.2, tested |

Focused tests after the fixes: `--test workspaces` O2/O3 + catalogue 4/4, `--test native o3_native` 1/1, `--test mcp`
7/7, `--lib workspaces` 7/7, clippy clean. No full regression run or benchmark (as instructed).

### Release

| Item | Result |
| --- | --- |
| Merge | `feat/o2-o3-bulk-files` into `main` without fast-forward: **`222edb5`**, pushed (feature branch pushed too). Commits since O1: `00f380a`, `9e06091`, `9b44c24`, `0b9cbda`, `4a82324`, `c398d8c` (final review), `44d4e38` (version 0.7.0), `3e06f82` (release notes, acceptance kit). Untracked `.fullrepo*` files untouched |
| Server | `fullrepo:222edb5` = `b763eeef1cc3`, built on the host from `git archive 222edb5` (`build-222edb5.log`, exit 0). Web, Postgres and sandbox images not rebuilt |
| Drain | 0 running executions, 0 running batches, 0 open workspaces before the switch |
| Backup | `/srv/fullrepo/backups/fullrepo-20261214T075407Z-pre-222edb5/`: `database.dump` (84.9 MB, 54 table-data sections), `blobs.tar.gz` (480.5 MB), `compose.yaml`, `.env` (0600), `containers-pre-222edb5.txt`; `SHA256SUMS` verified. `.env` unchanged (no new variables) |
| Switch | `fullrepo:prev` = `589aae685cc3` (`862f918`, 0.6.0); `docker compose up -d --no-deps --no-build --force-recreate server` |
| Downtime | `/healthz` probed every 0.1 s on the host: 43 failed probes over **7.5 s** (`probe-222edb5.log`) |
| Migration | Idempotent schema at start: `fullrepo_workspace_changes` (0 rows) with `_pkey`, `workspace_changes_idempotency_idx`, `workspace_changes_created_idx`. No error lines; container healthy, 0 restarts |
| Data | Row counts of all 55 tables before/after (`rowcounts-{pre,post}-222edb5.txt`): identical except `fullrepo_audit_events` +1 (`runner.connect` of the MacBook) and `fullrepo_audit_logs` +1 (a `SUSPICIOUS_ACTIVITY` warning for 101 requests from the Docker gateway: the deployment's own health probe), plus the new empty table |
| Other containers | Name, image and ID of every container on the host unchanged, except `fullrepo-server` |
| After | `/api/version` 0.7.0 `222edb5`, runner protocol 1; `/healthz`, `/`, `/install.sh`, `/.well-known/oauth-protected-resource/mcp`, `/api/downloads` 200; anonymous `/api/auth/self` and `POST /mcp` 401; runner WebSocket 101 |
| Agent connectivity | The MacBook agent `fr 0.3.0` reconnected by itself 4 s after the start (runner protocol 1). It was **not** updated or restarted (same process). Recorded capabilities: `fs.read_many`, `fs.read_range`, no `fs.move` |
| CLI/agent 0.7.0 | `release/build.sh 0.7.0 --cli --clean` at `222edb5`: 5 archives (macOS arm64/x86_64, Linux arm64/x86_64, Windows x86_64), `fullrepo-release verify` OK, published to `downloads` as **0.7.0 stable** (`minimumServer` 0.7.0, runner protocol 1). `resolve` gives 0.7.0 for macOS and Linux; `fr self-update --check` on the MacBook: "Available fr 0.7.0, Fits yes". The VS Code extension was not rebuilt (0.5.0 stays current) |
| MCP | Catalogue 76 tools (74 + 2), tested in `tools_are_listed…`. An authenticated production `tools/list` was **not** run here (it needs your credential); it is step 5 of the ChatGPT acceptance |

**Agent update** (on each device, when you choose):
```sh
fr self-update            # downloads 0.7.0, checks size and SHA-256, restarts a running agent; commands continue
fr --version              # fr 0.7.0
fr agent status           # running, connected
```
`fr self-update --rollback` returns to the previous binary. New install: `curl -fsSL https://fullrepo.iso.com.az/install.sh | sh`.

**ChatGPT connector:** Settings → Apps & Connectors → FullRepo → **Refresh**. Check `read_workspace_files` and
`apply_workspace_changes`, then start a new conversation. Reconnect only if the tools do not appear. Scenario:
[O2-O3-CHATGPT-ACCEPTANCE.md](O2-O3-CHATGPT-ACCEPTANCE.md).

### Rollback

1. Server:
   ```sh
   ssh lifehub 'docker tag fullrepo:prev fullrepo:latest && cd /srv/fullrepo && docker compose up -d --no-deps --no-build --force-recreate server'
   ```
   This goes back to `862f918` (0.6.0). 0.6.0 ignores `fullrepo_workspace_changes`. No database restore is needed:
   the schema change is additive.
2. Agent release: withdraw it with `DELETE /api/repositories/downloads/releases/0.7.0/publish` (0.3.0 is then current
   again). Devices that updated run `fr self-update --rollback`.
   - A 0.7.0 agent works with a 0.6.0 server for everything 0.6.0 offers. Its `fs.move` capability is unused.
   - `fr self-update` refuses 0.7.0 on a server below 0.7.0 unless `--force`.
3. Only if data is damaged: stop the server, restore `database.dump` and `blobs.tar.gz` from the pre-222edb5 backup, and
   start it again.

**Remaining limitations:** §10, plus:
- the per-file check-then-act window against external editors (§4.1);
- authenticated production MCP, and a 0.7.0 agent on a real device, are first exercised by the ChatGPT acceptance.
