# FullRepo frontend modernization

Base revision `679a38c`. The App Router contains 38 page entries corresponding to the 38 user-facing pages in the Vite route inventory. The Rust API client, existing feature models, and permission checks carry over. Repository navigation groups use effective permissions from Rust. Next serves browser routes, and the public edge routes backend namespaces directly to Rust.

## Feature inventory

Paths below are relative to `/{repo}` unless shown as global.

| Area | App Router paths | Verification scope |
| --- | --- | --- |
| Login and repositories | Global `/login`, `/` | OAuth entry, return path, cookie-backed session, repository creation, filtering and navigation |
| Source and history | Repository root, `tree/*`, `blob/*`, `blame/*`, `commits/*`, `commit/:id`, `compare/*`, `branches`, `tags` | Source browsing, slash refs, encoded paths, branch switching, refresh, source highlighting and line anchors. Detailed blame, tag mutation, and standalone commit history were outside the focused browser suite. |
| Search and dependency map | `search`, `map`; file outline and references in source viewer | Repository palette search and navigation, source outline and dependency tabs. Full search modes and complex dependency graphs were outside the focused browser suite. |
| Pull requests and review | `pulls`, `pulls/new`, `pulls/:id` | Status filtering and browser history, list to detail, diff, close, and persisted status. Approval, merge strategies, and reviewer permissions were outside the focused browser suite. |
| AI activity and findings | `activity`, `findings`, `findings/:id` | Route and API parity review. Full audit filters and findings actions were outside the focused browser suite. |
| Project documentation and context | `docs`, `docs/:id`, `docs/:id/edit`, `docs/new`, `docs/context`, `docs/reports/new` | Route and API parity review. Editing, version history, and report creation were outside the focused browser suite. |
| Automations and releases | `automations`, `releases`, `settings/automations`, `settings/releases` | Route and API parity review. Live execution, cancellation, and external release integration were outside the focused browser suite. |
| Connect AI | Global `/connect` | Token creation, one-time presentation, revocation, and the existing resource metadata path. External AI-client setup was outside the focused browser suite. |
| Repository administration | `settings`, `settings/rules`, `settings/members`, `settings/protected-paths`, `settings/webhooks`, `settings/task-tokens` | Rule validation errors, positive updates, persistence, and read-only navigation. Member management, path protection edits, webhook delivery, and task-token lifecycle were outside the focused browser suite. |
| Tasks | `tasks`, `tasks/:taskRef` | Existing routes and API behavior carried over. Task integration configuration and data changes were outside the focused browser suite. |

The inventory covers all implemented Vite routes. Native Agent, Devices, Sessions, Terminal, Downloads, and Deployment Metadata were outside frontend scope. Production SSO, public edge cutover, real devices, and external clients require environment-specific validation.

See the [frontend guide](../web/README.md) for local preview, library licenses, screenshot reproduction, and the component build and reverse-proxy configuration.

## Validation results

- ESLint, TypeScript, and the standalone production build passed.
- The Node 22 frontend container built successfully.
- All 11 Chromium tests passed against the standalone Next build, including four screenshot runs. The evidence contains 56 PNGs covering seven pages, before and after, in light and dark at 1440 px and 390 px.
- The browser fixture deliberately rejects an incorrectly encoded source path. The regression test covers both a space in a filename and a literal percent escape.
- A separate browser run used the built frontend container behind a local same-origin edge, the existing Rust binary, an isolated PostgreSQL instance, and a local OAuth issuer. It verified OAuth redirect, PKCE, nonce validation and the HttpOnly session, repository creation, branch switching, file navigation and refresh, PR diff and close, rule persistence and Rust's rejection of an unmarked cookie mutation, and MCP token creation, revocation and resource metadata.

## Design review pilot (superseded)

The warm-palette pilot for the catalog, overview and source workspace was replaced by the single FullRepo design system described in [UI-MODERNIZATION.md](UI-MODERNIZATION.md). Its screenshot spec was removed; `FULLREPO_UI_SCREENSHOTS` captures the current screens.
