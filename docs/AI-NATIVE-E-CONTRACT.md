# Phase E contract — Repository Rules

Shared contract for E1–E4 of `docs/AI-NATIVE-PLAN.md`. Principle: **the same server rules for humans
and AI**; no bypass flag in this phase (a manager disables a rule instead). All rules are **off by
default**, so existing repositories, the CLI and existing tests behave exactly as before.

The existing per-user/per-token Protected Paths (`fullrepo_path_rules`) stay as they are; the Rules
settings page links to them. This phase adds repository-wide rules next to them.

## Schema (migration `0009_repo_rules.sql`)

```sql
CREATE TABLE fullrepo_repo_rules (
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    kind          varchar(40) NOT NULL,
    enabled       boolean NOT NULL DEFAULT false,
    config        jsonb NOT NULL DEFAULT '{}',
    updated_at    timestamp NOT NULL,
    updated_by    bigint REFERENCES fullrepo_users(id),
    PRIMARY KEY (repository_id, kind)
);

-- PR approvals (E2 review rules). One per user per PR; valid only for the source head it was given on.
CREATE TABLE fullrepo_pull_approvals (
    pull_id     bigint NOT NULL REFERENCES fullrepo_pull_requests(id) ON DELETE CASCADE,
    user_id     bigint NOT NULL REFERENCES fullrepo_users(id),
    commit_id   varchar(128) NOT NULL,          -- source head at approval time
    created_at  timestamp NOT NULL,
    PRIMARY KEY (pull_id, user_id)
);
```

## Rule kinds and config

Path patterns (`patterns`) are globs on repository paths: `*` = any chars except `/`, `**` = any number
of path segments, `?` = one char; a pattern without `/` matches the file name at any depth
(`.env*` matches `a/b/.env.local`). Max 50 patterns, each ≤ 512 chars.

| kind | config (defaults) | enforced on |
|---|---|---|
| `blocked_paths` | `{"patterns": [".env", ".env.*", "**/*.pem", "**/id_rsa"]}` | any change (add/modify/delete/move) to a matching path is rejected on push, web commit, branch merge and PR merge |
| `protected_paths` | `{"patterns": ["**/migrations/**"], "branches": ["main"]}` | direct push / web commit to a listed branch touching a matching path is rejected; changes reach those branches only by PR merge, and such a PR needs ≥1 human approval |
| `branch_review` | `{"branches": ["main"], "approvals": 1}` (approvals 1–5) | direct push / web commit / branch merge into a listed branch is rejected (PR only); PR merge into it needs `approvals` valid human approvals |
| `secret_scan` | `{"extraPatterns": []}` (regexes, max 20) | added lines of changed text files (≤ 1 MiB, valid UTF-8) on push / web commit are scanned; any hit rejects. Built-in patterns: AWS access key id, private key blocks (`-----BEGIN … PRIVATE KEY-----`), FullRepo tokens `fr_…`, GitHub tokens `gh[pousr]_…`, Slack `xox[baprs]-…`, generic `(password|secret|api[_-]?key|token)\s*[:=]\s*['"][^'"]{8,}['"]`. The response names file + line, **never the matched text** |
| `commit_task_reference` | `{"pattern": "[A-Z][A-Z0-9]+-[0-9]+", "branches": []}` (empty = all branches) | every new commit message on push / web commit to a listed branch must match the regex |
| `ai_changes_human_approval` | `{}` | (a) an **ai** actor cannot push / web-commit / branch-merge directly to the repository default branch; (b) a PR whose source branch received any push or web commit from an ai actor (from `fullrepo_audit_events`, actions `push`/`commit.create`, outcome allowed, on that branch) needs ≥1 human approval to merge |
| `findings_block_merge` (E3) | `{"severities": ["high","critical"]}` | PR merge and branch merge are rejected while the source branch has findings with those severities in status `open`, `confirmed` or `needs_recheck` (findings with `branch` = source branch, or `pull_id` = the PR) |

Approvals: valid = given by a **human** actor with push permission who is **not the PR author**, on the
**current** source head commit. A new push to the source branch invalidates older approvals (they stay
in the table but no longer count).

## Enforcement

- One evaluator module (`rules.rs`) used by every write path: `sync.rs` push, `authoring.rs` commit,
  `branches.rs` merge, `pulls.rs` merge. Rules are checked inside the existing transaction, **before**
  the branch head moves.
- Violation → **403 `rule_violation`** with
  `{"violations":[{"rule": kind, "message": "...", "paths": [...]?, "commits": [...]?, "findings": [ids]?}]}`
  (all failing rules, not just the first). The existing audit middleware records it as blocked with
  reason `rule_violation`; add `details.rules` = list of failing kinds.
- PR `dryRun` merge and the new checks endpoint report the same violations without merging.

## API

| Method | Path | Permission | Result |
|---|---|---|---|
| GET | `/api/repositories/{key}/rules` | read | `{"rules":[{kind, enabled, config, description, updatedAt, updatedBy}]}` — every kind, defaults for unset ones |
| PUT | `/api/repositories/{key}/rules/{kind}` | manage | `{enabled, config}` validated per kind (400 with field) → Rule; audit `rule.update` |
| GET | `/api/repositories/{key}/pull-requests/{id}/checks` | read | `{"mergeable": bool, "checks":[{rule, passed, message, details}], "approvals":{"required": n, "valid": n, "approvers":[{email, commitId, current}]}}` |
| POST | `/api/repositories/{key}/pull-requests/{id}/approval` | push | approve current source head; author → 403 `self_approval`; ai actor → 403 `human_approval_required`; PR not OPEN → 400 |
| DELETE | `/api/repositories/{key}/pull-requests/{id}/approval` | push | withdraw own approval → 204 |

`description` is one plain sentence per kind (also used by MCP).

## E4. MCP tools

| tool | input | REST | flags |
|---|---|---|---|
| `get_rules` | `{repo}` | GET /rules — return only enabled rules + descriptions | read-only |
| `get_pull_checks` | `{repo, id}` | GET /pull-requests/{id}/checks | read-only |

Descriptions: call `get_rules` before changing code so commits are not rejected; AI cannot approve PRs.
Update the `initialize` instructions text accordingly.

## Web UI

- Settings → **Rules** (manage): one card per kind with enable toggle, config editor (pattern list,
  branch list, approvals number, regex), description, last change; link to Protected paths.
- PR page: **Checks** section (each rule passed/failed with message, approvals x/y with approvers,
  Approve / Withdraw buttons for eligible users), Merge button disabled with the reasons when
  `mergeable` is false; show 403 `rule_violation` violations from a merge attempt as a list.
- Commit/push errors already show the server message; make sure web commit (file edit) shows the
  violations list readably.
