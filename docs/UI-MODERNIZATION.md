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
| Main dashboard and activity | `/` | repositories, `/api/runners`, per-repo pulls + checkpoints | **new** | A |
| Repositories, repository overview | `/`, `/{repo}` | info, refs, tree, commits, `stats`, `checkpoints` | **new** | A |
| Code explorer and file management | `tree/*`, `blob/*`, `blame/*` | tree, content, blame, outline, graph | styled | B |
| Branches, tags, commit history | `branches`, `tags`, `commits/*`, `commit/:id`, `compare/*` | branches, sync/refs, commits, compare | styled | B |
| Pull requests, code review, diffs | `pulls`, `pulls/new`, `pulls/:id` | pull-requests, checks, analysis | styled | B |
| Global and repository code search | `search`, command palette | search | styled | B |
| Tasks and automation | `tasks`, `tasks/:ref`, `automations`, `settings/automations` | tasks, automations, automation-runs | tasks **new**, automations styled | A / D |
| AI checkpoints and cross-client handoff | `tasks`, `tasks/:ref`, overview, dashboard | `checkpoints`, `checkpoints/:ref?version=` (read-only in UI) | **new** | A |
| Devices and runners | dashboard panel | `/api/runners`, pause/resume/revoke, enrollments | panel **new**; device page and actions API only | C |
| Native and sandbox workspaces | — | `workspaces/:id` (read, tree, files, changes, commit, destroy) | gap: no list endpoint; reachable by ID from checkpoints | C |
| Executions, terminal output, logs | — | `executions/:id`, logs, output, input, cancel | gap: no list endpoint; reachable by ID | C |
| Browser sessions, screenshots, diagnostics | — | `workspaces/:id/browser/{op}` (POST, MCP-driven) | gap: no session list or stored screenshots | D |
| AI connections, MCP, tokens | `/connect`, `settings/task-tokens` | auth/tokens, task-tokens | styled | E |
| Releases and downloads | `releases`, `settings/releases` | releases, `/api/downloads*` | releases styled; downloads API only | E |
| Findings, docs, context, map | `findings*`, `docs*`, `map` | findings, docs, context, graph | styled | B / E |
| Permissions, security, audit, settings | `settings/*`, `activity` | permissions, rules, path-rules, members, webhooks, audit | styled | E |

No route was removed. `features/RepoList.tsx` became the dashboard repository table; its create dialog moved to
`features/NewRepositoryDialog.tsx`.

### Honesty rules applied

- Every figure is an API answer. Cross-repository figures (open PRs, checkpoints) query the 12 most recently updated
  repositories and say so in the UI when there are more.
- Checkpoint summaries are labelled as written by the AI client; branch, head, workspace and freshness as the server's.
- The UI does not save, restore or reset checkpoints: the API allows saving only for AI clients through tokens, and the
  UI shows checkpoints read-only.
- No controls without an endpoint: device enrollment points to `fr agent setup`; no workspace/execution lists until the
  backend lists them (needs a decision before Phase C: add list endpoints, or reach them only through tasks/checkpoints).

## Verification

```sh
cd web
npm run lint && npm run typecheck
FULLREPO_SERVER=http://127.0.0.1:4190 npm run build
FULLREPO_TEST_PRODUCTION=1 npx playwright test                       # 10 passed against the production build
FULLREPO_UI_SCREENSHOTS=../review-screenshots npx playwright test ui-screenshots
```

The browser fixture (`web/tests/fixture.mjs`) is synthetic and mirrors the Rust response shapes, including the S2 runner
list, S5 checkpoint list/detail with freshness, task detail `checkpoint`, and repository stats. Screenshots:
`review-screenshots/{desktop,tablet,mobile}/{light,dark}/` (1440, 900 and 390 px): the four new screens plus the unmigrated code explorer and pull request, captured against the production build. With the dev server, the existing
suite is flaky under two workers on both this branch and `feat/modern-ui`; against the production build it passes.

## Progress and handoff

Checkpoint for the next client (FullRepo checkpoint API not used from this session: it needs an AI task token).

- Done: audit; Phase A design system and shell; Main Dashboard; Repository Overview; Tasks & AI checkpoints list and
  task checkpoint detail; fixture and screenshot spec; lint, types, production build, browser suite.
- Waiting: visual approval of the three screens before Phases B–F.
- Next action after approval: Phase B, starting with the code explorer and pull request review (`tree/blob`, `pulls/:id`)
  on `.panel`/`.dt`/`.page-header`, then branches, commits and search.
- Decision needed for Phase C: list endpoints for workspaces and executions (backend change) or ID-only navigation.
