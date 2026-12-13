# FullRepo UI modernization

Branch `feat/ui-modernization` (worktree `../FullRepo-ui`), based on `feat/modern-ui` (Next.js App Router) with `main`
(S4 browser, S5 checkpoints, 0.4.0) merged in. Not merged and not deployed. S7 is not started.

## Visual references

`~/Desktop/UI/10.jpg` (AI Providers table) is the primary reference: near-black zinc canvas, hairline borders, an
inverted primary button (white in dark, black in light), a bordered data table with quiet headers, pill status chips.
Images 1–9 inform individual screens: 1 dashboard and grouped sidebar, 2 repository health strip, 3 code explorer,
4 diff review, 5 device fleet table, 6 workspaces with context and status, 7 list plus log detail, 8 browser studio,
9 checkpoint sessions. The FullRepo blue "F" mark stays the brand and gives the single accent colour.

## Design system (Phase A)

| Piece | Where | Notes |
| --- | --- | --- |
| Tokens | `web/src/index.css` | Zinc neutrals, `--primary`/`--primary-fg` inverted actions, blue accent, good/bad/warn/info soft pairs, diff colours. Light and dark. The earlier warm "pilot" palette is gone. |
| Shared classes | `web/src/design.css` | Shell, `.page`, `.page-header`, `.button`, `.toolbar`, `.segmented`, `.stat-strip`, `.panel`, `.dt` (data table), `.chip`, `.dot`, `.row-list`, `.kv`, `.split`, `.grid-2`, checkpoint layout. Header comment lists the vocabulary. |
| Components | `web/src/components/ui.tsx` | New `PageHeader`, `Stat`, `StatusDot`; `Box`, `Badge`, `btn`, `btnPrimary`, `input`, `Empty` restyled so unmigrated pages match. |
| Shell | `AppShell.tsx`, `RepoLayout.tsx` | One shell for every page (the pilot/non-pilot split is removed). Sidebar groups: Workspace; Repository; Collaboration; AI & automation; Administration. `bleed` for the source explorer. |
| Responsive | `design.css` media queries | ≥1280 full tables; 1101–1279 secondary columns hidden; ≤1100 single column, 2×2 stats; ≤767 drawer navigation, icon search, compact tables. |

## Feature coverage matrix

Status: **new** = rebuilt in the new design; **styled** = existing screen, inherits the new tokens/shell, layout to be
redone in its phase; **API only** = backend exists, no UI yet; **gap** = no backend support for a list/overview yet.

| Area | Routes | Backend | Status | Phase |
| --- | --- | --- | --- | --- |
| Main dashboard and activity | `/` | repositories, runners, `/api/workspaces`, `/api/executions`, per-repo pulls + checkpoints | **new** (running executions, open workspaces, activity feed) | A, revised |
| Repositories, repository overview | `/`, `/{repo}` | info, refs, tree, commits, `stats`, `checkpoints` | **new** | A |
| Code explorer and file management | `tree/*`, `blob/*`, `blame/*` | tree, content, blame, outline, graph, path search | **new**: go to file across closed folders | B |
| Branches, tags, commit history | `branches`, `tags`, `commits/*`, `commit/:id`, `compare/*` | branches, sync/refs, commits, compare | styled | B (remaining) |
| Pull requests, code review, diffs | `pulls`, `pulls/new`, `pulls/:id` | pull-requests, checks, analysis | detail **new**: review bar, tabs with `?tab=`, overview with checks and merge; list styled | B |
| Global and repository code search | `search`, command palette | search | styled | B (remaining) |
| Tasks | `/tasks`, `/{repo}/tasks`, `tasks/:ref` | tasks, checkpoints | **new** (account-wide and per repository) | A, revised |
| Automation | `automations`, `settings/automations` | automations, automation-runs | styled | D |
| AI checkpoints and cross-client handoff | `/checkpoints`, `tasks/:ref`, overview, dashboard | `checkpoints`, `checkpoints/:ref?version=` | **new**: continuation prompt, links, freshness, version comparison (read-only) | A, revised |
| Devices and runners | `/devices`, dashboard | `/api/runners`, pause, resume, revoke | **new** (enrollment stays in `fr agent setup`) | C |
| Native and sandbox workspaces | `/workspaces`, `/{repo}/workspaces`, `/{repo}/workspaces/:id` | **new** list endpoints; read, changes | **new** | C |
| Executions, terminal output, logs | `/executions`, `/{repo}/executions`, `/{repo}/executions/:id` | **new** list endpoints; read, logs, cancel | **new** (log follows while running) | C |
| Interactive terminal input | — | `executions/:id/input`, `output` (native PTY) | API only | C (remaining) |
| Browser sessions, screenshots, diagnostics | — | `workspaces/:id/browser/{op}` (POST, MCP-driven, nothing stored) | gap: no session list or stored screenshots to show | D |
| AI connections, MCP, tokens | `/connect` (nav: AI connections), `settings/task-tokens` | auth/tokens, task-tokens | styled | E |
| Releases and downloads | `/downloads`, `releases`, `settings/releases` | `/api/version`, `/api/downloads`, releases | downloads **new**; releases styled | E |
| Findings, docs, context, map | `findings*`, `docs*`, `map` | findings, docs, context, graph | styled | E |
| Permissions, security, audit, settings | `settings/*`, `activity` | permissions, rules, path-rules, members, webhooks, audit | styled | E |

Backend additions (commit `77275fa`): `GET /api/workspaces`, `GET /api/repositories/{key}/workspaces` (status
`open`/`closed`/one state, `runnerId`, `before`, `limit` 1–100) and `GET /api/executions`,
`GET /api/repositories/{key}/executions` (status `active`/`finished`/one state, `workspaceId`, `before`, `limit`). Same
ownership as reading one item; task tokens only their own workspaces in their repository; account-wide lists drop
repositories the caller can no longer read. New repositories cannot take the keys of top-level pages (`devices`,
`workspaces`, `executions`, `tasks`, `checkpoints`, `downloads`, `connect`, …). An existing repository with such a key
would be shadowed in the web UI by the page; its API and CLI access are unaffected.

No route was removed. `features/RepoList.tsx` became the dashboard repository table; its create dialog moved to
`features/NewRepositoryDialog.tsx`.

### Honesty rules applied

- Every figure is an API answer. Cross-repository figures (open PRs, checkpoints) query the 12 most recently updated
  repositories and say so in the UI when there are more.
- Checkpoint summaries are labelled as written by the AI client; branch, head, workspace and freshness as the server's.
- The UI does not save, restore or reset checkpoints: the API allows saving only for AI clients through tokens, and the
  UI shows checkpoints read-only.
- No controls without an endpoint: device enrollment points to `fr agent setup`; cancel shows only with push permission
  while running; pause, resume and revoke are the runner owner's (the server refuses AI tokens).
- Runtime pages say "Runners are not enabled on this server" when the endpoints answer 404.
- The continuation prompt names MCP tools and the task, never tokens or secrets.

## Verification

```sh
cd web
npm run lint && npm run typecheck
FULLREPO_SERVER=http://127.0.0.1:4190 npm run build
FULLREPO_TEST_PRODUCTION=1 npx playwright test                       # 18 passed against the production build
FULLREPO_UI_SCREENSHOTS=../review-screenshots npx playwright test ui-screenshots
```

The browser fixture (`web/tests/fixture.mjs`) is synthetic and mirrors the Rust response shapes, including the S2 runner
list, S5 checkpoint list/detail with freshness, task detail `checkpoint`, and repository stats. Screenshots:
`review-screenshots/{desktop,tablet,mobile}/{light,dark}/` (1440, 900 and 390 px), 15 screens, captured against the
production build. `quality.spec.ts` checks token contrast (≥ 4.5:1 in both themes), keyboard paths (skip link, sidebar,
collapsible sections, copy controls, visible focus on every control) and overflow with very long names, commands and
branches at 390, 900 and 1440 px. `phase-b.spec.ts` covers the pull request tabs, review bar and go to file. Server:
`cargo test -p fullrepo-server --test workspaces workspaces_and_executions_are_listed` and `--test repos`. With the dev server, the existing
suite is flaky under two workers on both this branch and `feat/modern-ui`; against the production build it passes.

## Progress and handoff

Checkpoint for the next client. The FullRepo checkpoint API needs an AI task token, which this session does not have, so
this section is the handoff.

- Done: Phase A (approved with revisions); revisions 1–5 and 7 (typography and contrast, global navigation, live
  dashboard, checkpoint handoff, mobile collapsing, keyboard/contrast/overflow checks); list endpoints for workspaces and
  executions; Phase C pages (devices, workspaces, executions, execution logs); Phase B pull request detail and go to file.
- Next: Phase B remaining (pull list, commits, branches, search on `.dt`/`.page-header`); Phase D (automations; Browser
  Studio needs stored sessions or screenshots on the server before a page can show anything); Phase E (settings,
  AI connections page, releases, findings, docs); Phase F (full visual pass, remaining unmigrated pages).
- Not merged, not deployed, S7 not started.
