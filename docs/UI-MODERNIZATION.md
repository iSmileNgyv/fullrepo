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
| Branches, tags, commit history | `branches`, `tags`, `commits/*`, `commit/:id`, `compare/*` | branches, sync/refs, commits, compare | styled, page headings added | B |
| Pull requests, code review, diffs | `pulls`, `pulls/new`, `pulls/:id` | pull-requests, checks, analysis | detail **new**: review bar, tabs with `?tab=`, overview with checks and merge; list styled | B |
| Global and repository code search | `search`, command palette | search | styled, page heading added | B |
| Tasks | `/tasks`, `/{repo}/tasks`, `tasks/:ref` | tasks, checkpoints | **new** (account-wide and per repository) | A, revised |
| Automation | `automations`, `settings/automations` | automations, automation-runs | styled | D |
| AI checkpoints and cross-client handoff | `/checkpoints`, `tasks/:ref`, overview, dashboard | `checkpoints`, `checkpoints/:ref?version=` | **new**: continuation prompt, links, freshness, version comparison (read-only) | A, revised |
| Devices and runners | `/devices`, `/devices/:id`, dashboard | `/api/runners`, pause, resume, revoke, repositories, enrollments | **new**: detail with shared projects and file/command/PTY/browser permissions, repository assignment, Add device (one-time token with both setup commands) | C |
| Native and sandbox workspaces | `/workspaces`, `/{repo}/workspaces`, `/{repo}/workspaces/:id` | **new** list endpoints; read, changes, tree, files, destroy | **new**: names first, file browser, end workspace | C |
| Executions, terminal output, logs | `/executions`, `/{repo}/executions`, `/{repo}/executions/:id` | **new** list endpoints; read, logs, cancel, input, output | **new**: followed log, full screen, terminal input and Ctrl-C/Ctrl-D, complete output read from the device | C |
| Browser sessions, screenshots, diagnostics | `/{repo}/workspaces/:id/browser` | `workspaces/:id/browser/{op}` | **new**: Browser Studio drives the native session's browser (navigate, history, viewport, screenshot, console, network, accessibility, close). No history of past sessions: the server stores none | D |
| AI connections, MCP, tokens | `/connect` (nav: AI connections), `settings/task-tokens` | auth/tokens, task-tokens | styled | E |
| Releases and downloads | `/downloads`, `releases`, `settings/releases` | `/api/version`, `/api/downloads`, releases | downloads **new** (server, fr CLI, native agent and VS Code versions told apart); releases styled | E |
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
FULLREPO_TEST_PRODUCTION=1 npx playwright test                       # 35 passed against the production build
FULLREPO_UI_SCREENSHOTS=../review-screenshots npx playwright test ui-screenshots
```

The browser fixture (`web/tests/fixture.mjs`) is synthetic and mirrors the Rust response shapes, including the S2 runner
list, S5 checkpoint list/detail with freshness, task detail `checkpoint`, and repository stats. Screenshots:
`review-screenshots/{desktop,tablet,mobile}/{light,dark}/` (1440, 900 and 390 px), 15 screens, captured against the
production build. `quality.spec.ts` checks token contrast (≥ 4.5:1 in both themes), keyboard paths (skip link, sidebar,
collapsible sections, copy controls, visible focus on every control) and overflow with very long names, commands and
branches at 390, 900 and 1440 px. `phase-b.spec.ts` covers the pull request tabs, review bar and go to file; `ux-followups.spec.ts` the device detail, names, full-screen log, terminal input, PR tabs on phones and Downloads versions; `phase-d.spec.ts` Browser Studio, workspace files, ending a workspace and adding a device; `sweep.spec.ts` opens all 45 routes at 390 and 900 px and fails on any page error or horizontal overflow. Server:
`cargo test -p fullrepo-server --test workspaces workspaces_and_executions_are_listed` and `--test repos`. With the dev server, the existing
suite is flaky under two workers on both this branch and `feat/modern-ui`; against the production build it passes.

## S6 final polish (review of the 108 screenshots)

Not committed, not merged, not deployed: the changes are in the working tree of `feat/ui-modernization` for review.
`review-screenshots.zip` was not touched.

### Responsive fixes and their causes

| Problem | Cause | Fix |
| --- | --- | --- |
| Mobile Browser Studio: header over the title and *Close browser* | The capture ran with the page scrolled (152 px after clicking the tabs). A full-page capture paints the sticky header and the fixed skip link at that offset; in the browser itself the header sat correctly at the top. The skip link was only moved off screen with `transform`, so any shifted rendering showed it | Skip link clipped (`clip-path`, 1 px) until `:focus-visible`; captures scroll to the top, drop focus and wait for fonts and images |
| *Skip to content* visible | Same as above | Visible only with keyboard focus; still the first Tab stop and still moves focus to the content |
| Tablet sidebar | Full 232 px sidebar at 768–1279 px | The existing collapse (`data-collapsed`, `fullrepo-sidebar` in local storage) defaults to the 56 px icon rail on tablets unless the person chose otherwise; links keep `aria-label` and a tooltip |
| Mobile Dashboard | Five stats in three rows, all panels open | Stats in a swipeable row; open workspaces and activity collapsed on phones |
| Mobile Checkpoint Detail | Server facts list between summary and actions | Facts in a closed "Server-verified facts" section on phones; beside the summary on wider screens |
| Settings → Members at 320 px | Role select with long option text wider than the screen | `max-width: 100%` |
| Small touch targets (WCAG 2.5.8) | Copy buttons 22 px, file rows 20 px, map depth buttons, checkboxes | 28 px copy buttons; rows, links and checkboxes enlarged at ≤ 1024 px |

### Browser Studio: backend capabilities checked and what the UI does

| Capability | Backend (device driver, `browser/{op}`) | UI |
| --- | --- | --- |
| Navigate, back, forward, reload, viewport presets | Yes | Address bar, history buttons, Desktop/Tablet/Mobile |
| Screenshot (viewport or full page) | Yes, bounded image; full files stay on the device | Fit to frame, zoom 25–400 %, drag to pan (keyboard: arrows), full screen |
| Click, hover, focus, fill, type, clear, select, check, uncheck | Yes, on elements found by role and name, label, text, placeholder, test id or CSS selector | *Interact* panel; targets picked from the accessibility tree |
| Click at a screen position | **No** (`x`/`y` only scroll) | Not offered; the page says so |
| Scroll | Yes (`mouse.wheel` offset or to an element) | Scroll up/down |
| Keyboard | Yes, key presses on an element or the page | *Press key* (Enter, Tab, Escape, arrows, Page Up/Down, Backspace) |
| Console, network, accessibility | Yes | Resizable side column on desktop, tabs below the page on phones |
| Reconnect | `navigate` reopens a closed browser; device offline answers `runner_offline` | Offline message with *Reconnect* |
| Origin, ownership, permission | Enforced by device and server | Unchanged; refusals shown as the server's message (origin), or the page explains (no push permission, sandbox, device offline) |

### Terminal Studio

xterm.js 5.5 (`@xterm/xterm`, MIT), loaded only on execution pages.

| Need | Backend | UI |
| --- | --- | --- |
| Keyboard input, special keys | `POST executions/:id/input` with `data` (≤ 64 KB) | Keystrokes batched every 40 ms; key bar Esc, Tab, arrows; a line field for phone keyboards |
| Ctrl-C, Ctrl-D | `signal: interrupt / eof` | Sent as signals (also when typed) |
| Live output | Stored log, read forward in pages of 20 | Polled every second while running; follows the end, *Jump to latest* after scrolling up |
| Reconnect | Polling is stateless | Back-off up to 10 s, *Reconnecting…* status, *Retry now* |
| Large output | Log pages; complete output on the device in ranges | Chunks of 500 entries on request; *On device* reads 256 KB pieces |
| Full screen | — | Yes (Esc leaves it unless the live terminal needs Esc) |
| Live versus history | Execution status and `pty` | Status line: *Live terminal*, *Running (no terminal input)*, *Historical log* |
| Resize | **No**: the device opens a fixed 120×40 PTY, no resize call | Terminal rendered at 120 columns, scrolls sideways when narrower |

### Backlog (needs backend work; not faked in the UI)

1. Terminal resize: a resize call to the device (PTY window size).
2. Streaming output (WebSocket or server-sent events) instead of one-second polling.
3. Browser: click at a screen position and drag; a stream of the page instead of screenshots.
4. Browser session history and kept screenshots (the server stores none).
5. Account-wide audit view (audit is per repository).

### Older pages brought onto the design system

Pull requests list (shared header, shared tabs), Findings, Automations, Docs (home, project context), Releases, New pull
request, New report and every Settings page (shared header; settings navigation styled like the sidebar). Commits,
Commit, Compare keep their layouts, which already use the shared panels and tokens. No functionality removed.

### Acceptance

**Synthetic (browser fixture with the Rust response shapes, production build).**

- `acceptance.spec.ts`: all 45 routes at 320, 390, 430, 768, 900, 1024 and 1440 px with no page errors and no horizontal
  overflow. At ≤ 768 px it also checks every visible control in the content and the top bar for clipping, for being covered
  by another element, and for the 24 px target size (WCAG 2.5.8, including its spacing exception). It also covers the skip
  link, the tablet rail and the browser and terminal states: no push permission, device offline, disconnect and reconnect,
  zoom, pan, fit, full screen, element interaction, keystrokes, special keys, signals, lost connection and resume, read-only
  terminal, lost command, historical log.
- `quality.spec.ts`: text contrast of the tokens (≥ 4.5:1, both themes), keyboard paths, visible focus.
- Earlier specs (journeys, workbench, phase B and D, follow-ups) still pass.
- Final run against the production build: 49 passed, 4 skipped (screenshot specs that run only with their output variable set), 156 screenshots.

**Real native device (this Mac, arm64): `deploy/s6-acceptance/evidence/native-device-e2e-macos.txt`.** Run with
`cargo test -p fullrepo-server --test native` and `FULLREPO_AGENT_BROWSER_DIR=~/.fullrepo-agent/browser`. A real `fr agent`
process, a real PTY and real Playwright Chromium, against a local server and a disposable Postgres schema (not
production). 9 of 9 passed: sharing and native commands, streamed output and terminal input with Ctrl-C, 3 MB output read
in ranges from the device, restart, lost and interrupted commands, refusal of strangers and unshared capabilities,
sessions ended by the owner, the browser workflow, and forms, origin boundary, redaction and cleanup. The web UI was not
driven against a real device: that needs the server with SSO in front of a browser, which belongs to the deployment
acceptance and was not run (production untouched).

**Screenshots** (`review-screenshots-final/{desktop,tablet,mobile}/{light,dark}/`, 1440, 768 and 390 px): the 18 earlier
screens plus the 8 older pages, each captured after its content is visible, loading indicators are gone, fonts and images
are decoded, the page is at the top and nothing has focus.

## Release review (0.5.0)

| Area | Result |
| --- | --- |
| Authentication, SSO | Unchanged: Rust keeps login, the OIDC callback, sessions, CSRF and tokens; the web has no secrets and calls the same-origin API. The edge sends `/auth/*` to Rust, so the registered redirect URI is unchanged |
| Authorization of the new lists | Owner only (`w.user_id`), task tokens only their own workspaces in their repository, per-repository read check; account-wide lists drop repositories no longer readable. Tested (`workspaces_and_executions_are_listed_…`) |
| Terminal input, cancel | Server requires push permission on the repository and a usable workspace of the caller; the UI only hides controls |
| Browser | Every operation goes through the existing endpoint: push permission, own native session, browser-enabled project, allowed origins enforced on the device; screenshots are bounded answers rendered as `data:` images (allowed by the CSP) |
| Security headers | **Fixed before release:** Next.js did not send the headers the Rust server sends. `next.config.ts` now sets the same `X-Frame-Options`, `nosniff`, CSP, referrer and permissions policies, and `no-store` on pages (hashed assets keep their cache) |
| Route collisions | Production has a repository `downloads` (the downloads repository). Only its overview URL is shadowed by the Downloads page; its other pages work (verified on the production build); links to such repositories open their code. New repositories cannot take page names |
| Legacy URLs | All 37 Vite routes exist in the Next app with the same paths |
| Next.js production | Standalone server in its own image (`web/Dockerfile`), `FULLREPO_EDGE_PROXY=1` at build (no rewrites), no telemetry, no `X-Powered-By` |
| Dependencies | `npm audit --omit=dev`: 0 vulnerabilities; runtime licences MIT/ISC, fonts OFL-1.1; one new dependency `@xterm/xterm` 5.5 (MIT) |
| Protocol compatibility | Runner protocol 1 unchanged, no MCP tool change. The deployed agent `fr 0.3.0` (`d028c90`) has every browser action, PTY input and output range the web uses: **no agent update needed** |

## Deployment (2026-12-13, 0.5.0)

| Item | Result |
| --- | --- |
| Merge | `feat/ui-modernization` into `main` without fast-forward: `0afe204`, pushed normally. `main` had no commits since the branch merged it; `FullRepo-design-next` and the untracked `.fullrepoignore` files untouched |
| Components changed | **server** (`fullrepo:0afe204` = `b4ec8e1b3663`, 0.5.0) and **web** (new service `fullrepo-web`, `fullrepo-web:0afe204` = `8851059c48fc`, Next.js standalone). CLI, native agent, VS Code extension not rebuilt or republished |
| Images | Built on the host from `git archive 0afe204` (`src.0afe204`, logs `build-0afe204.log`, `build-web-0afe204.log`) while the old server ran; web image checked in an isolated container (200, security headers), server binary checked to start |
| Backup | `backups/fullrepo-20261213T180849Z-pre-0afe204/`: `database.dump` (84.8 MB, 53 table-data sections), `blobs.tar.gz` (480.5 MB, 22 997 entries), `compose.yaml`, `.env` (0600), `Caddyfile`, `containers-pre-0afe204.txt` (64 containers); `sha256sum -c` OK. Also `compose.yaml.pre-0afe204` and `/var/www/html/OrderHub1/Caddyfile.pre-fullrepo-0afe204` |
| Configuration | `compose.yaml`: service `web` (`fullrepo-web`, network `edge`, no published port). Edge Caddy, FullRepo block only: `/api`, `/auth`, `/mcp`, `/.well-known`, `/healthz`, `/runner`, `/install.sh` → `fullrepo-server:8081`, everything else → `fullrepo-web:3000`; validated with `caddy validate`, applied with a graceful `caddy reload` (no restart). SSO, domain, MCP endpoint and `.env` unchanged |
| Switch | `fullrepo:prev` = `4ca7f3df0f5a` (`bdb65bc`, 0.4.0), `latest` = `b4ec8e1b3663`; `docker compose up -d --no-deps web`, then `--force-recreate server`. Only `fullrepo-server` was recreated and `fullrepo-web` created; no other container touched |
| Downtime | API (`/healthz`, 0.1 s probes): **4.6 s**. Web pages: **75.5 s** — see the incident below |
| Incident | The shared Caddy container mounts the Caddyfile as a single file; the host file had been replaced earlier by another edit, so the container kept reading an older copy (identical content until this change). The first reload therefore kept sending pages to the server, which no longer serves them (404 from the switch). Fixed by writing the current file into the container's copy and reloading; the running configuration was compared first and differed only in FullRepo's block. A restart of the Caddy container reads the host file, which has the same content |
| After | `/api/version` 0.5.0 `0afe204`, runner protocol 1; pages 200 with the security headers; `/auth/login` 302; `/.well-known/oauth-protected-resource/mcp` 200; `/install.sh` 200; anonymous `/api/auth/self`, `/api/runners`, `/api/workspaces`, `/api/executions`, `POST /mcp` 401; runner WebSocket 101. Containers healthy, 0 restarts, 0 error lines |
| Preserved | Repositories 11, commits 156, branch heads 17, releases 2, user tokens 6, devices 1 (the MacBook, reconnected by itself), checkpoints 4. No schema change in 0.5.0 |
| Agent | The MacBook stays on `fr 0.3.0`: runner protocol 1, every browser action, PTY input and output range used by the web exist in it. No update needed |
| MCP | No tool change (72 with runners on); a live `tools/list` through production MCP was not run (needs your credential) |

### Rollback

1. Server: `docker tag fullrepo:prev fullrepo:latest && docker compose up -d --no-deps --no-build --force-recreate server` (back to `bdb65bc`, 0.4.0, which serves its own web UI).
2. Edge: write `/var/www/html/OrderHub1/Caddyfile.pre-fullrepo-0afe204` over the live Caddyfile **and** into the container's
   `/etc/caddy/Caddyfile` (`docker exec 25baa62a526f_orderhub-caddy sh -c 'cat /var/www/html/OrderHub1/Caddyfile > /etc/caddy/Caddyfile'`),
   then `caddy reload --config /etc/caddy/Caddyfile --adapter caddyfile`.
3. Web: `docker compose stop web` and restore `compose.yaml.pre-0afe204`.
No database restore is needed (no schema change); data backup: `backups/fullrepo-20261213T180849Z-pre-0afe204/`.

### Production acceptance

Prepared, not run: [deploy/s6-acceptance/PRODUCTION-ACCEPTANCE.md](../deploy/s6-acceptance/PRODUCTION-ACCEPTANCE.md). The
synthetic frontend acceptance and the real native-device E2E above are not production acceptance.

## Hotfix web 0.5.1 (2026-12-13): React error #31 on runner hosts

| Item | Detail |
| --- | --- |
| Symptom | Production pages with devices (Dashboard, Devices, device detail) failed with *Minified React error #31: object with keys {os, arch}* |
| Root cause | The server answers a runner's `host` as an object, `{"os":"macos","arch":"aarch64"}` (`runners.rs`, enrollment and list). The web typed it as `string \| null`, the synthetic fixture used strings (`'macOS 26 · arm64'`), and three components rendered it as a React child (`Dashboard.tsx`, `DevicesPage.tsx`, `DevicePage.tsx`); device search also called `toLowerCase()` on it |
| Fix | `RunnerHost` type (`os`, `arch`, both optional) and `hostLabel()` ("macOS · arm64", empty when unknown) used everywhere; `profiles` typed `string[]`. With the right type, TypeScript rejects rendering the object |
| Audit of other new responses | Workspace `source.files`/`bytes` numbers, `runner` objects rendered by field, execution fields, checkpoint `verified.workspace.device` (rendered by `name`), freshness executions, downloads manifests, browser answers, workspace tree entries: consistent with the Rust shapes |
| Fixture | Runner hosts now use the server's object shape |
| Regression test | `web/tests/host-shape.spec.ts` serves the production runner (plus a host without `arch` and a `null` host): fails on the deployed 0.5.0 source (error boundary), passes with the fix |
| Deployment | Web only: `fullrepo-web:a8382fb` = `39718327abc2` built on the host from `git archive a8382fb web`, checked in an isolated container; `fullrepo-web:prev` = `8851059c48fc`; `docker compose up -d --no-deps --no-build --force-recreate web`. Web unavailable **3.3 s**, API not interrupted; server (`0afe204`), database and Caddy untouched |
| Rollback | `docker tag fullrepo-web:prev fullrepo-web:latest && docker compose up -d --no-deps --no-build --force-recreate web` |

## Progress and handoff

Checkpoint for the next client. The FullRepo checkpoint API needs an AI task token, which this session does not have, so
this section is the handoff.

- Approved: the 15 screens of the previous review and their responsive variants (do not redesign them again).
- Done since: device detail, readable names, full-screen log and terminal input, PR tabs on phones, component versions on
  Downloads; Browser Studio; workspace file browser and ending; Add device; page headings on Branches, Tags, Search, Map
  and Blame; sweep of every route at 390 and 900 px.
- Remaining, functional: nothing known without backend work. Backend-dependent: a history of browser sessions or kept
  screenshots (the device keeps artifacts, the server stores none); an account-wide audit view (audit is per repository).
- Remaining, cosmetic (lower priority by instruction): pull list, commits, commit, compare, findings, docs, automations and
  settings pages still use their earlier layouts under the new tokens and shell.
- Deployed 2026-12-13 as 0.5.0 (`0afe204`); production acceptance prepared, to be run by the owner.
- Not merged, not deployed, S7 not started.
