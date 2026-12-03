# Phase G contract — Reports

Shared contract for G1–G3 of `docs/AI-NATIVE-PLAN.md`. Decision 2: **FullRepo computes the numbers,
AI only writes the commentary.** Decision 4: reports are pages in the Docs `reports` section (phase D),
not a separate module. Numbers are stored next to the page by the server, so nobody (human or AI) can
edit them through the docs API.

## G1. Stats

`GET /api/repositories/{key}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` — permission **read**.
- Period = UTC days, both inclusive (`from 00:00` … `to 24:00`). Default `to` = today (UTC), `from` = `to` − 6.
  `from > to`, bad date or a range over 366 days → 400 `invalid_request` with field `from`/`to`.
- No new tables for G1; everything is counted from existing tables. "Now" values are taken at request time.

```json
{"period": {"from": "2026-11-27", "to": "2026-12-03"},
 "generatedAt": "…",
 "commits":  {"total": 12, "human": 8, "ai": 4, "branches": [{"branch": "main", "commits": 7}]},
 "pulls":    {"opened": 3, "merged": 2, "closed": 0, "openNow": 1},
 "findings": {"new": 5, "bySeverity": {"info":0,"low":1,"medium":2,"high":2,"critical":0},
              "byCategory": {"security":2,"bug":1,"performance":0,"quality":2,"documentation":0,"other":0},
              "closed": {"fixed":1,"dismissed":0,"false_positive":1},
              "openNow": 9, "blockingNow": 2},
 "docs":     {"updated": 4, "flaggedOutdated": 1, "outdatedNow": 2},
 "tasks":    {"started": 2, "finished": {"done":1,"failed":0,"cancelled":0}},
 "blocked":  {"total": 3, "byReason": [{"reason": "task_branch_only", "count": 2}]}}
```

Definitions (all limited to the repository and the period unless "Now"):
- `commits.total` = rows of `fullrepo_commits` by `created_at`; `branches` = top 10 by count, ties by name.
  `human`/`ai` = `fullrepo_audit_events` with action `push` or `commit.create`, outcome `allowed`, by
  `actor_kind`, summing `details.commits` when present (push), else 1. (So human + ai may differ from
  total for history imported before phase A; that is fine and the UI says "from audit".)
- `pulls.opened` = PRs by `created_at`; `merged`/`closed` = PRs with that status whose `updated_at` is in
  the period; `openNow` = status `OPEN` now.
- `findings.new` (+ `bySeverity`, `byCategory`, every key always present) = findings by `created_at`;
  `closed` = `fullrepo_finding_events` with `to_status` in fixed/dismissed/false_positive by `created_at`;
  `openNow` = status open/confirmed/needs_recheck; `blockingNow` = the C1 blocking definition.
- `docs.updated` = `fullrepo_doc_versions` rows by `created_at` (section `docs` and `context` only);
  `flaggedOutdated` = `fullrepo_doc_events` kind `outdated`; `outdatedNow` = non-archived pages with `outdated`.
- `tasks.started` = task tokens with `task_ref` by `created_at`; `finished` = by `finished_at` and status.
  Uses the retained token rows only.
- `blocked` = audit events with outcome `blocked`, grouped by `reason` (null → `"unknown"`), top 10.

The server reads `details.commits` only if the push audit already writes it; if it does not, count 1 per
push event and note it in the code. Do not change the audit format for this.

## G2. Report pages

Migration `0011_report_stats.sql`:
```sql
ALTER TABLE fullrepo_doc_pages    ADD COLUMN stats jsonb;   -- current numbers, reports only
ALTER TABLE fullrepo_doc_versions ADD COLUMN stats jsonb;   -- numbers of that version
```

`POST /api/repositories/{key}/reports` — permission **push**.
Body `{"from", "to", "title"?, "commentary"}` — `from`/`to` as in G1 (both required here), `commentary`
Markdown 1–50 000 chars, `title` 1–200 (default `Report <from> – <to>`).
- Server computes the G1 stats for the period and saves a Docs page in section `reports`, slug
  `report-<from>-<to>`. If a non-archived page with that slug exists, a **new version** of it is saved
  (fresh stats, new commentary); otherwise a new page (version 1). Written as the caller (actor kind/agent
  from the User), same audit as docs: `doc.create` / `doc.update`, plus audit `report.write`
  (details `{pageId, version, from, to}`).
- Page `content` = the commentary only. `stats` (page + version row) = the computed JSON.
- Response 201 (new) / 200 (new version): the Page JSON.

Docs API changes:
- Page JSON gets `"stats": {...} | null`; `GET /docs/{id}?version=` returns that version's stats.
- `PUT /docs/{id}` on a page with stats keeps the stats unchanged (copies the current stats to the new
  version row). The docs API never accepts `stats` from input (unknown field, ignored).
- Phase F task reports have `stats: null`; nothing changes for them.

## G3. MCP tools

| tool | input | REST | flags |
|---|---|---|---|
| `get_repo_stats` | `{repo, from?, to?}` | GET /stats | read-only |
| `write_report` | `{repo, from, to, title?, commentary}` | POST /reports | write_enabled |

Descriptions: call `get_repo_stats` first and write the commentary about those numbers; never type numbers
into the commentary that the stats do not contain; the server attaches the real numbers to the report
itself. Update the `initialize` instructions with one sentence about reports. Tool count becomes 26.

## Web UI

- Docs page view: when a page has `stats`, show a **"Numbers (computed by FullRepo)"** card above the
  Markdown (period, commits human/ai, PRs, findings by severity, docs, tasks, blocked), also for old
  versions. The editor edits only title/content.
- Docs tab, Reports section: **"New report"** — pick period (presets: last 7 days, last 30 days, custom),
  live preview of `/stats` for that period, commentary textarea (optional hint: "or ask your AI to write it
  with `write_report`"), save → POST /reports → open the page. Push permission only.
- **Branches page: Delete button** (not part of the plan items, requested by the owner). Uses the existing
  `DELETE /api/repositories/{key}/branches/{branch}`; shown when the repo context says the user can delete
  branches; never for the default branch; confirm dialog with the branch name; show server errors (e.g.
  403 `task_branch_only`, rule violations) readably; refresh the list after success.
