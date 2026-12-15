# Browser handoff (human in the loop)

Status: 0.8.0, **in production since 2026-12-15** (server `18b499d`, `fr` 0.8.0 published); acceptance passed on
macOS. See [Deployment](#deployment-2026-12-15). Builds on the S4 browser of native sessions ([NATIVE-AGENT.md](NATIVE-AGENT.md#browser));
no new transport, endpoint family or permission.

An AI client driving the browser of a native session reaches a page only a person may get past: a sign-in, MFA, a
CAPTCHA. It must not ask for the password, and it must not watch the person typing it. With a handoff the person
takes over the **same** browser profile in a visible window on their own device, does what is needed, and hands it
back. The AI goes on signed in, and it never received credentials, cookies, tokens or anything of the sign-in itself.

## Flow

```
AI                               server                         device (fr agent + driver)          person
browser_navigate url ─────────▶  /browser/navigate ──────────▶  headless: app → 302 → sign-in page
browser_request_handoff ──────▶  /browser/handoff  ──────────▶  headless closes; same profile opens
  {reason, timeoutSeconds}       audit browser.operate             in a visible window at that page,
                                                                   + control tab (Resume AI / Cancel) ──▶ signs in, MFA…
browser_screenshot ───────────▶  ───────────────────────────▶  handoff_active (refused)
browser_handoff_status wait=20 ▶  /browser/handoff_status ───▶  waiting … (long poll)
                                                                                                    ◀── Resume AI
                                                                 window closes; profile opens headless
                                                                 with cookies + storage, page reopened
                                                                 without code/state
                               ◀──────────────────────────────  {handoff: resumed, page: {url, title}}
browser_inspect … (signed in)
```

## Design

| Part | Where | What it does |
| --- | --- | --- |
| MCP tools | `fullrepo-server/src/mcp/tools/workspace.rs` | `browser_request_handoff` (`url?`, `reason?`, `timeoutSeconds?` 30–1800, default 600) and `browser_handoff_status` (`wait?` 0–20 s, read-only). `browser_close` withdraws a pending handoff |
| REST | `fullrepo-server/src/runners/workspaces/browser.rs` | Two more operations of the existing `POST /api/repositories/{key}/workspaces/{id}/browser/{op}`: `handoff`, `handoff_status`. Same checks as every browser operation: the caller's own native session, `push` access, the device still shares the project with `--allow-browser`. Arguments checked; `handoff` audited (`browser.operate`, `op: handoff`); errors `handoff_active` (409), `handoff_unavailable` (409) |
| Agent | `fullrepo-runner/src/browser.rs` | Refuses a handoff without a desktop session (Linux/WSL: `DISPLAY`/`WAYLAND_DISPLAY`, with `:0`/`wayland-0` as fallback for user services); keeps a browser with a pending handoff from being closed as idle; answers `handoff_status` without starting a browser |
| Driver | `fullrepo-runner/src/browser/driver.mjs` | The handoff itself, below |

The driver (Node, Playwright, one per session):

1. **Hand over.** Captures the AI browser's cookies and the `localStorage`/`sessionStorage` of its page's origin (in
   memory), closes the headless browser and opens the **same profile directory** with `headless: false`, a real window
   size and no device emulation. The network boundary is the same code: request routing plus the filtering proxy, so
   only loopback and the project's `--browser-origin` list are reachable, also for the person. The captured state goes
   into the new browser (session-only cookies too, which a profile does not keep; storage via a blank page of the
   origin answered inside the browser, never from the network). The page opens; a control tab is added.
2. **Suspend the AI.** While a handoff is `starting`, `waiting`, `resuming` or `ending`, every operation but
   `handoff_status` and `close` is refused with `handoff_active`, so no screenshot, page text, HTML, console or network
   list. Console and network recording is off (`quiet`), so nothing of the sign-in is kept to be read later either.
   Blocked requests are reduced to their origin and reported once after the handoff.
3. **Control tab.** Served on `http://fullrepo-handoff.localhost/<token>` (24 random bytes) through a route of that
   tab only. Its Resume AI / Cancel buttons POST to `<token>/resume` or `<token>/cancel`. A page in the window cannot
   press them: requests from other tabs never reach that route (and they lack the token); the AI has no operation that
   resumes. If the person closes the control tab while the window stays open, it comes back.
4. **Resume AI.** Captures the cookies and storage of the page the person ended on, closes the window, opens the
   profile headless again with them and opens that page without sign-in callback parameters (`code`, `state`,
   `session_state`, `iss`, tokens; in the query or the fragment), so a one-time code is never sent twice. Recording
   resumes. `handoff_status` answers `resumed` with the page (URL redacted as always, title).
5. **Cancel, timeout, closed window.** The window closes and the AI gets its browser back as it was before the
   request (the state captured in step 1); nothing of the person's window is passed on. Note that cookies which the
   site stored persistently in the profile during the handoff stay in the profile, as with any use of it.
6. **AI withdraws.** `browser_close` during `waiting` ends the handoff (`cancelled`) and leaves no browser.

URL redaction now also covers the fragment (`#code=…&access_token=…`), for every browser answer.

Found and fixed on the way, for every browser session:

- The driver's origin proxy ended refused connections without an error listener; a browser resetting such a
  connection (a closing window, Chrome's own calls to Google services, which a visible Chromium makes constantly)
  ended the driver with `read ECONNRESET`, seen by the AI as `browser_closed`. Every proxied socket now has one, and the
  driver logs any stray error instead of dying on a rejected promise.
- `browser/driver.log` is appended to (with a start line per driver, renewed past 1 MiB) instead of being replaced at
  each start, so the log of a driver that ended is still there.

## Security properties

| Requirement | How it holds | Tested |
| --- | --- | --- |
| Credentials, cookies, tokens never reach the AI | Typed into a window the AI cannot observe; no recording during the handoff; state carried inside the driver process only; callback parameters stripped; status answers carry no URL/title of the person's window | e2e: password, session cookie, one-time code and storage token absent from every answer (status, console, network with headers, page HTML) |
| AI suspended during human control | Driver refuses all but status/close (`handoff_active`) | e2e: screenshot, inspect, console, network, interact, navigate, a second handoff refused |
| Only the person resumes | Control route bound to the control tab + random token; no AI operation resumes | e2e: a page POSTing to the exact resume URL fails, the handoff stays open |
| Origin restrictions preserved | Same routing + proxy in the visible window | e2e: the person's navigation to a non-listed origin is blocked and never reaches the server; Chrome's own calls to Google (autofill, password leak check) are blocked too |
| Repository and project permissions | Same REST path and checks as every browser operation | e2e: project without `--allow-browser` → `not_authorized`; another member → `workspace_not_found`; schema/argument violations refused |
| Cancel / timeout / disconnect | Control tab Cancel; driver timer; window `close` event; session end and agent stop close the driver and its browser | e2e: each of them |

Not covered: a person who types a secret into a page the AI later reads (e.g. a profile page showing it), and
what the site itself shows after sign-in: the AI is meant to see the signed-in application.

## Platforms

| Platform | Handoff window |
| --- | --- |
| macOS | Works when the agent runs in the person's login session (`fr agent autostart`, a LaunchAgent). Tested on macOS 27, Apple silicon, Chromium |
| Linux | Needs a desktop session: `DISPLAY` or `WAYLAND_DISPLAY`; a `systemd --user` service started without them uses `:0` (`/tmp/.X11-unix/X0`) or `wayland-0` (`$XDG_RUNTIME_DIR/wayland-0`) when present. No display: `handoff_unavailable`. Not run on a Linux desktop yet |
| Windows | There is no native Windows agent; the agent runs in WSL (as on the ISO Home PC). WSLg shows the window on the Windows desktop through the Linux rules above. Not run on Windows yet |

Engines: the handoff uses the session's engine. Tested with Chromium.

## Tests

- `cargo test -p fullrepo-server --test native -- browser_handoff` (needs `FULLREPO_AGENT_BROWSER_DIR` pointing at an
  agent's Playwright install and a desktop: it opens real windows). The person is
  `tests/fixtures/handoff-person.mjs`, attached to the visible window through a remote-debugging port that only the
  test variable `FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT` opens; `FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS` shortens the
  timeout. The test app (`tests/fixtures/browser-app.mjs`) signs in like OpenID Connect: form POST, a one-time `code`
  on a callback, a session-only cookie, tokens in `sessionStorage` and `localStorage`.
- `cargo test -p fullrepo-runner --lib browser`: display rules, embedding, and the driver's Node tests
  (`src/browser/driver.test.mjs`: fragment redaction, callback stripping, origins).
- `cargo test -p fullrepo-server --lib browser`: argument checks of `handoff` and `handoff_status`.
- `cargo test -p fullrepo-server --test workspaces -- tools_are_listed`: the two tools and their annotations.

## Acceptance: ProcuraX sign-in

A dedicated, read-only browser project: no write, no commands, only a browser limited to ProcuraX and its identity
provider. Nothing in ProcuraX, Keycloak or their data is changed: the run only signs in and reads pages.

```sh
mkdir -p ~/FullRepoNativeTest/procurax-browser-handoff
fr agent share ~/FullRepoNativeTest/procurax-browser-handoff --name procurax-browser-handoff \
  --repository procurax-frontend --read-only --allow-browser \
  --browser-origin https://procurax.iso.com.az --browser-origin https://auth.iso.com.az
```

1. `browser_navigate https://procurax.iso.com.az/` → `/signin`; the AI follows the sign-in button to
   `auth.iso.com.az` (Keycloak).
2. `browser_request_handoff {reason: "Sign in to ProcuraX"}` → a window opens on the owner's device.
3. The owner signs in (and MFA if asked) and presses **Resume AI**.
4. `browser_handoff_status {wait: 20}` → `resumed`, page on `procurax.iso.com.az`, signed in.
5. `browser_inspect` / `browser_screenshot` of the signed-in application; console and network contain nothing of the
   sign-in.

Result on 2026-12-15 ([evidence](../deploy/browser-handoff-acceptance/evidence-macos.txt)), local FullRepo server
with the branch's code, this Mac, real ProcuraX and Keycloak: **passed** (run 2). The AI reached Keycloak through the
sign-in button; the owner signed in in the window and pressed Resume AI (35 s); the AI was back on
`https://procurax.iso.com.az/`, signed in (the application, no sign-in form: 23,363 characters of accessibility tree,
78 links), and took a screenshot. Strict checks over everything the AI received since the handoff found no
credential, token, cookie name, callback code, login action or request to another origin; the console held only the
note of blocked origins (Chrome's autofill and password-leak-check services). Run 1 had passed the same flow but ended
red on a false positive (the bare word `password` matched `passwordsleakcheck-pa.googleapis.com`); the checks were
made credential-shaped and broader before run 2.

## Compatibility

| Combination | Result |
| --- | --- |
| Server 0.8.0 + agent 0.8.0 | Everything, handoff included |
| Server 0.8.0 + agent 0.3.x–0.7.0 | Everything as before. `browser_request_handoff` and `browser_handoff_status` answer `runner_unsupported` ("update the agent"), checked on the server from the agent's capability list (`browser.handoff`): nothing is sent to the device. Tested by removing the capability from a device's record |
| Server 0.7.0 or older + agent 0.8.0 | Everything the server offers. The server ignores the unknown capability string; the agent's other changes (proxy fix, appended log, fragment redaction) apply |
| MCP clients | Two new tools; no existing tool changed its name, arguments or result shape (`browser_close` only gained a sentence and, during a handoff, a `handoff` field in its answer). Clients that do not refresh their tool list keep working without the new tools |
| Runner protocol | Unchanged (1). The handoff travels as two operations of the existing `browser.op` job |
| Database | No schema change |

## Release 0.8.0

Version `0.8.0` in `cli/Cargo.toml`, notes `release/notes/0.8.0.md`; deployed as below after approval.

### Server deployment (after approval)

As for 0.7.0 ([O2-O3-REPORT.md §12](optimization/O2-O3-REPORT.md#release)), on `ssh lifehub`, `/srv/fullrepo`:

1. **Drain, without interrupting anything.** Wait until there are 0 running executions, 0 running batches and no
   browser operation in flight (queries as for 0.7.0). Open sessions may stay open: a native session lives on its
   device and survives a server restart; an agent reconnects by itself within seconds and its running commands go on.
   Only an MCP call that is in flight during the ~8 s switch fails, which is why the drain waits for none.
2. **Backup**: `database.dump`, `blobs.tar.gz`, `compose.yaml`, `.env` into
   `/srv/fullrepo/backups/fullrepo-<UTC>-pre-<commit>/` with `SHA256SUMS`. No new environment variables.
3. **Build** the server image on the host from `git archive <merge commit>` as `fullrepo:<commit>`; tag the running
   one `fullrepo:prev`. The web image is rebuilt only for the one-line Browser Studio hint (optional; the API works
   without it).
4. **Switch**: `docker compose up -d --no-deps --no-build --force-recreate server`; probe `/healthz` every 0.1 s to
   measure the downtime.
5. **Check**: `/api/version` = 0.8.0 and the commit; `/healthz`, `/install.sh`, `/api/downloads` 200; runner WebSocket
   101; anonymous `POST /mcp` 401; agents reconnected (the MacBook's 0.7.0 agent without `browser.handoff`); row counts
   unchanged; every other container unchanged.

Rollback: `docker tag fullrepo:prev fullrepo:latest && docker compose up -d --no-deps --no-build --force-recreate
server` (no schema change, so no restore).

### Agent release (after the server)

On the build Mac, at the merge commit: `release/build.sh 0.8.0 --cli --clean --notes release/notes/0.8.0.md`, then
`cli/target/release/fullrepo-release verify dist/0.8.0` and `fullrepo-release publish dist/0.8.0 --server
https://fullrepo.iso.com.az --repository downloads` (stable, `minimumServer` 0.8.0). Withdraw with `DELETE
/api/repositories/downloads/releases/0.8.0/publish`.

### macOS agent upgrade (each Mac, when you choose)

`fr self-update` restarts a running agent. Running commands continue under their supervisors and sessions survive,
but **open terminals end and open browsers close**. So, to interrupt nothing:

```sh
fr agent status                  # sessions and running commands (commands survive the restart)
pgrep -fl .fullrepo-agent/browser/profiles   # an open session browser (closes with the restart)
fr self-update --check           # "Available fr 0.8.0, Fits yes" once the server runs 0.8.0
fr self-update --no-agent-restart   # install now; the running agent keeps going on 0.7.0
# later, when no terminal or browser is in use (running commands continue across the restart):
fr agent restart
fr --version                     # fr 0.8.0
fr agent status                  # running, connected
```

A handoff needs the agent in your login session, which is how `fr agent autostart` starts it (a LaunchAgent).
`fr agent browser status` should show Chromium ready (Playwright 1.66.0, unchanged). Back: `fr self-update
--rollback`, then `fr agent restart` at a quiet moment.

**ChatGPT connector**: Settings → Apps & Connectors → FullRepo → **Refresh**, check `browser_request_handoff` and
`browser_handoff_status`, start a new conversation.

## Deployment 2026-12-15

| Item | Result |
| --- | --- |
| Merge | `feat/browser-handoff` into `main` without fast-forward: **`18b499d`**, pushed |
| Drain | 0 running executions and 0 running batches, checked before the backup and again right before the switch. 3 open native sessions left open (they live on the devices) |
| Backup | `/srv/fullrepo/backups/fullrepo-20261215T175305Z-pre-18b499d/`: `database.dump` (128.0 MB, 55 table-data sections), `blobs.tar.gz` (617.3 MB), `compose.yaml`, `.env` (0600), `containers-pre-18b499d.txt`; `SHA256SUMS` verified. No new environment variables |
| Image | `fullrepo:18b499d` = `0dca0c9f1efa`, built on the host from `git archive 18b499d` with `FULLREPO_BUILD_VERSION=0.8.0`, `FULLREPO_BUILD_COMMIT=18b499d` (`build-18b499d.log`, exit 0). Source in `/srv/fullrepo/src` (previous in `src.pre-18b499d`). Web, Postgres and sandbox images not rebuilt: the web UI keeps 0.5.1 without the one-line `handoff_active` hint |
| Switch | `fullrepo:prev` = `b763eeef1cc3` (`222edb5`, 0.7.0); `docker compose up -d --no-deps --no-build --force-recreate server` |
| Downtime | `/healthz` every 0.1 s on the host: 33 failed probes over **6.8 s** (`probe-18b499d.log`) |
| After | `/api/version` 0.8.0 `18b499d`, runner protocol 1; container healthy, 0 restarts, no error lines; `/healthz`, `/`, `/install.sh`, `/api/downloads`, `/.well-known/oauth-protected-resource/mcp` 200; anonymous `POST /mcp` and `/api/auth/self` 401; runner WebSocket `/runner/v1` 101 |
| Data | Row counts of all tables before/after identical except `fullrepo_audit_events` +2 (`runner.connect`, `mcp.call`) and `fullrepo_audit_logs` +1 (the health probe's `SUSPICIOUS_ACTIVITY` warning, as in 0.7.0). No schema change |
| Other services | Name, image and ID of every container on the host unchanged except `fullrepo-server`: ISO Observe (`observe-api`, `-gateway`, `-db`, `-vector`, `-dashboards`), ProcuraX, Keycloak, AI Hub and the rest untouched |
| Agents | Both devices (ISO Home PC, MacBook), `fr` 0.7.0, reconnected by themselves within seconds, not restarted. They report `browser.op` and not `browser.handoff`: everything works as before, a handoff on them is refused with `runner_unsupported` |
| MCP | Authenticated production `tools/list` (owner's token, HTTP 200): **78 tools**, among them `browser_request_handoff` (`readOnlyHint` false) and `browser_handoff_status` (`readOnlyHint` true), both `canPush` like every browser tool |
| `fr` 0.8.0 | `release/build.sh 0.8.0 --cli --clean` at `18b499d`: 5 archives (macOS arm64/x86_64, Linux arm64/x86_64, Windows x86_64), `fullrepo-release verify` OK, published to `downloads` as **0.8.0 stable** (`minimumServer` 0.8.0, runner protocol 1). The macOS arm64 archive downloaded from production matches its SHA-256 and reports `fr 0.8.0`; `fr self-update --check` on the MacBook: "Available fr 0.8.0, Fits yes". VS Code extension not rebuilt |

Rollback: server as in [Server deployment](#server-deployment-after-approval) (`fullrepo:prev`, no restore needed);
agent release withdrawn with `DELETE /api/repositories/downloads/releases/0.8.0/publish`.

## Remaining limitations

- **Linux desktop and Windows (WSLg) not run.** The display rules are implemented and unit-tested; a window on a Linux
  desktop or through WSLg on the Home PC was not opened. The agent in WSL on the Home PC runs as a `systemd --user`
  service; whether WSLg's display reaches it there is unverified. Without a display the answer is
  `handoff_unavailable`, never a hidden window.
- **No native Windows agent**, so no handoff on Windows outside WSL.
- **Chromium only tested.** Firefox does not start on macOS 27 at all; WebKit was not run with a handoff.
- **A person is needed at the device.** A headless server or an agent started over SSH without a desktop session
  cannot hand over (`handoff_unavailable` on Linux; on macOS the window opens only in a logged-in session).
- **What the profile keeps stays.** Cookies the site stores persistently during a cancelled handoff remain in the
  project's profile, as with any use of it; delete `~/.fullrepo-agent/browser/profiles/<project>` to forget them.
- **`sessionStorage` and `localStorage` of one origin are carried**: that of the page the person ends on. IndexedDB and
  in-memory state of the page are not; an app that keeps its session only there signs in again (silently, through
  the identity provider's cookie, in the common case).
- **Blocked services in the window.** The window follows the project's allowed origins: Chrome's own services
  (autofill, password leak check) and any CAPTCHA provider on another origin are blocked unless listed with
  `--browser-origin`.
- **One handoff per session at a time**, at most 30 minutes.
- **What the AI may read afterwards is the signed-in application**, including anything the site itself displays
  (names, e-mail addresses). That is the purpose; a site that displays a secret after sign-in shows it to the AI too.
