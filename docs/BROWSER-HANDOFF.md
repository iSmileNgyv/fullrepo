# Browser handoff (human in the loop)

Status: implemented on branch `feat/browser-handoff`, not released or deployed yet. Builds on the S4 browser of native
sessions ([NATIVE-AGENT.md](NATIVE-AGENT.md#browser)); no new transport, endpoint family or permission.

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

Result of the run on 2026-12-15 ([evidence](../deploy/browser-handoff-acceptance/evidence-macos.txt)), local FullRepo
server, this Mac: the AI reached Keycloak through the sign-in button, the owner signed in in the window (561 s) and
pressed Resume AI; the AI was back on `https://procurax.iso.com.az/`, signed in (full application, no sign-in form),
inspected it and took a screenshot. After the handoff its console held only the note of blocked origins (Chrome's
autofill and password-leak-check services), its network log nothing, no request to `auth.iso.com.az`, no callback.
The run itself ended red on a false positive of its last check (the word `password` matched the blocked host
`passwordsleakcheck-pa.googleapis.com`); the check now looks for credential-shaped text.
