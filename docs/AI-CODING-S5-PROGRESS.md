# S5 development checkpoints and handoff: progress

Branch `feat/s5-handoff` from `main` at `6002379` (S4 deployed, 0.3.0). Merged (`bdb65bc`) and deployed as 0.4.0. S6 not started.
This file is for a session that has to continue the work; the final report is `AI-CODING-S5-REPORT.md`.

## Design (decided)

Reuses, does not duplicate:
- Task identity = the existing external `taskRef` (task tokens, `ai/<taskRef>` branches, `get_task`). No task object.
- Freshness = branch heads and the commit graph (`commits::Graph`), workspace content hashes (S3 `fs.manifest`
  through `source::compute`), execution rows reconciled by the runner gateway (S0/S3.1 lease, `lost`, `interrupted`).
- Authorization = the workspace rule (owner only, task token only its own; others get 404).
- Secrets = the built-in secret patterns of the repository rules (`rules::builtin_secrets`).
- Attribution = `User` (user, credential, actor kind, agent) as doc versions record it.

New:
- Table `fullrepo_checkpoints` in `src/checkpoints/schema.sql`, idempotent, applied on every start (like
  `releases/schema.sql`), no numbered migration (keeps the image-switch rollback of S2).
- A checkpoint is immutable and numbered per (repository, user, taskRef); saving names `expectedVersion` (0 for the
  first). A second writer from the same version gets 409 `checkpoint_conflict` with the latest version.
- `verified`: filled by the server at save time (branch and head, default branch head, workspace and device, changed
  files with hashes and a `changesHash`, executions and their status). `summary`: written by the AI (objective,
  acceptance criteria, completed, remaining, decisions with reasons, blockers, evidence references, next action),
  bounded, refused when it contains a secret pattern. No free-form notes, no conversation, no client choice.
- Reading a checkpoint computes `freshness` live: superseded version, branch same/advanced/diverged/deleted with the
  commits since, default branch moved, workspace changes same/changed/unknown with the differing paths, each
  execution's current status with guidance (running: follow, never start again; lost/interrupted: never repeated),
  executions started after the checkpoint. A `workspaceId` argument compares with another session (recovery after the
  old one ended).
- REST: `POST/GET /api/repositories/{key}/checkpoints`, `GET .../checkpoints/{taskRef}?version=&workspaceId=`.
- MCP: `save_checkpoint`, `get_checkpoint` (latest or a version, with freshness = resume), `list_checkpoints`
  (history; without taskRef the latest of each task). Always on; workspace parts only when runners are enabled.
- Retention: 90 days, expired rows purged when the same user saves again.

## Status

- [x] Survey of existing infrastructure, branch created.
- [x] Schema + `src/checkpoints.rs` (save, list, read with freshness).
- [x] Workspace/execution helpers in `src/runners/workspaces.rs` (`handoff_*`).
- [x] MCP tools + instructions + schema test cases (tools/list guard 56 000 → 60 000 bytes).
- [x] Focused tests `tests/handoff.rs` (harness = false); native harness moved to `tests/native_support/`. 6/6 pass.
- [x] Docs: MCP.md, AI-CODING-PLAN.md S5 section, S5 report, S4 report acceptance evidence, cross-client scenario.
- [x] Final review, merge `bdb65bc`, deployed as 0.4.0 (see the report's deployment record).
- [x] Acceptance environment on the Mac: project `s5-handoff-acc`, task `S5-ACC-1213`.
- [ ] Cross-client acceptance (owner): [CROSS-CLIENT-ACCEPTANCE.md](../deploy/s5-acceptance/CROSS-CLIENT-ACCEPTANCE.md).

## How to run the focused tests

Postgres test container `fullrepo-test-pg` on port 55432 must be running. Disk: `CARGO_INCREMENTAL=0`, watch `df -h /`.

```
cd cli && CARGO_INCREMENTAL=0 cargo test -p fullrepo-server --test handoff
```
