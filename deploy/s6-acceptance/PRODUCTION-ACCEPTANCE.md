# S6 production acceptance (0.5.0) — to be run by the owner

Real production only: https://fullrepo.iso.com.az, your SSO account, the connected MacBook. Nothing here is filled in
from the synthetic browser fixture; record each result (pass/fail, time, a note or screenshot) in the last column.

Evidence that already exists and is **not** production acceptance:

- Synthetic frontend acceptance (fixture with the Rust response shapes, production build): 49 tests, 45 routes at seven
  widths, 156 screenshots. See `docs/UI-MODERNIZATION.md`.
- Real native-device E2E against a local server (this Mac, real `fr agent`, PTY, Chromium): 9/9,
  `evidence/native-device-e2e-macos.txt`.

| # | Check | Steps | Result |
| --- | --- | --- | --- |
| 1 | Login and logout | Open the site signed out → SSO page → back on the Dashboard with your name in the sidebar. Sign out (sidebar) → signed out; `/api/auth/self` answers 401 | |
| 2 | Repository browsing | Dashboard lists the 11 repositories; open `fullrepo` → overview, Code, a file with syntax highlighting, Blame, History | |
| 3 | Search | Repository search for a known symbol; *Go to file* in the explorer; the command palette (Ctrl/⌘ K) | |
| 4 | Existing pull requests | Pull requests list (open/closed tabs) → one pull request: Files changed, Overview (checks, approvals, merge box), Merge analysis, Findings | |
| 5 | Connected MacBook | Devices → the MacBook is *Online*, `fr 0.3.0`; its detail page lists the shared projects (`native-agent-test`, `s4-browser-demo` with Browser, `s5-handoff-acc`) with the right permissions | |
| 6 | Native workspace | From an AI client (or `create_workspace`) open a native session on a shared project → it appears under Workspaces and on the Dashboard; workspace detail shows files and changes | |
| 7 | Terminal execution | Run a command in that session (`start_execution`) → Executions lists it; its page shows the output, then *Historical log* after it ends | |
| 8 | Interactive PTY | Start a command with `pty: true` that reads input (e.g. `read name; echo hi $name; sleep 60`) → the page says *Live terminal*; type a name and Enter, then Ctrl-C → the output shows the reply and `^C`, the status ends | |
| 9 | Browser Studio, real Chromium | Workspace on `s4-browser-demo` → *Browser Studio* → open its local app → a real screenshot; zoom, pan, fit, full screen; Console, Network, Accessibility; pick an element and *Click*; an external URL is refused | |
| 10 | Checkpoint history | Repository of S5-ACC-1213 → Tasks → `S5-ACC-1213` → checkpoint with versions; compare versions; freshness; copy the continuation prompt; Checkpoints page lists it | |
| 11 | AI connections and MCP | AI connections: create and revoke a token; ChatGPT connector *Refresh* (or reconnect) shows the same 72 tools as 0.4.0; one read tool works | |
| 12 | Downloads and versions | Downloads shows Server 0.5.0, fr CLI 0.3.0, Native agent (in fr for macOS, Linux), VS Code extension; `/install.sh` downloads | |
| 13 | Mobile and desktop | On a phone: Dashboard, a checkpoint, a pull request (tabs scroll sideways), the menu; on a desktop: the same pages; light and dark | |

If any check fails: note it here and do not use the failing feature; rollback steps are in `docs/UI-MODERNIZATION.md`
(*Deployment*).
