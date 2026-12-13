# AI Coding: S4 report, browser and visual development

Date: 2026-12-13. Branch `feat/s4-browser` (worktree `../FullRepo-s4`), released as **0.3.0**; see
[Final checks](#final-checks-before-deployment), [Deployment](#deployment-2026-12-13) and the
[production acceptance](#production-acceptance-result-owner-2026-12-13-pass) (passed). S5 is on `feat/s5-handoff`.

S4.0 was accepted after test C. An ordinary ChatGPT Plus conversation saw tool images returned as `content` (text and
image blocks, no `outputSchema`, no `structuredContent`) at 480×320 and at 1280×800, and both answers were exact
([S4.0 report](AI-CODING-S4.0-REPORT.md#owner-test-c-result-2026-12-13-pass)). S4 builds the browser on that result.
AI clients can now open a local web application on the owner's machine, see screenshots of it, inspect and use it,
read its console and network traffic, change the code and verify the result visually.

## Status

| Part | State |
| --- | --- |
| Browser in native sessions (`fr agent`, Playwright Chromium) | Implemented, tested on macOS (arm64) |
| 7 MCP tools, screenshots as `content` images | Implemented, tested through MCP |
| Desktop, tablet, mobile and custom viewports | Implemented, tested (desktop, mobile) |
| Accessibility tree, text, HTML, layout inspection | Implemented, tested (aria, layout) |
| Interaction (click, fill, type, press, select, check, scroll, wait) | Implemented; click tested end to end, others smoke-tested in the driver only |
| Console errors and network requests, response bodies | Implemented, tested |
| Reload and visual verification after code changes | Implemented, tested end to end |
| Real ChatGPT acceptance scenario | **Passed in production, 10/10** ([result](#production-acceptance-result-owner-2026-12-13-pass)); procedure: [CHATGPT-ACCEPTANCE.md](../deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md) |
| Linux device | Tested on Ubuntu 24.04 x86_64 (Playwright's image): install, all three engines, focused checks ([Final checks](#final-checks-before-deployment)) |
| Engines: Chromium (default), Firefox, WebKit | Implemented through the same tools (`engine` on `browser_navigate`); Firefox does not start on macOS 27 ([limits](NATIVE-AGENT.md#browser-engine-limitations)) |
| Browser for sandbox workspaces | Not built |

## How it works

```
AI client ──MCP──▶ FullRepo server ──signed job "browser.op"──▶ fr agent (device) ──stdin/stdout JSON──▶ driver.mjs ──▶ Playwright Chromium
           ◀── text + image ◀── bounded answer ◀──────────────────────────── full screenshots, logs, profile stay here
```

- **Server** (`runners/workspaces/browser.rs`): `POST /api/repositories/{key}/workspaces/{id}/browser/{op}` for
  `navigate`, `screenshot`, `inspect`, `interact`, `console`, `network` and `close`. It checks the caller's own
  workspace on an online device (`usable`, `push` access, exactly as `start_execution` does), that the session is native,
  and that the device's agent has the browser and still shares the project with `browser` allowed. It accepts only the
  known arguments of each operation. It sends the job and sets the picture budget from the MCP response limit. It
  audits state changes (`browser.operate` for navigate, interact and close) and redacts credential shapes in all text.
- **MCP** (`mcp/tools/workspace.rs`): seven tools on those endpoints. They declare no `outputSchema` and return
  `content` only: the answer as a JSON text block and, for screenshots, an image block after it, which is the shape that
  passed S4.0. `browser_screenshot`, `browser_inspect`, `browser_console` and `browser_network` carry
  `readOnlyHint: true` (they observe; clients need not ask for confirmation). All seven require `push`. The server
  instructions tell the model to forward a returned image into its visual context when it is not visible, as the owner
  observed in S4.0.
- **Agent** (`fullrepo-runner/src/browser.rs`, `native.rs`): `browser.op` is a native-only job, like `exec.output`.
  The agent starts one Node process per session on first use, running the embedded `browser/driver.mjs` with a minimal
  environment in its own process group. It sends one request at a time and allows 23 s per operation. It closes the
  browser when the session ends, on `fr agent end-sessions`, `unshare` or `stop`, after 30 idle minutes, or when the
  driver stops answering (the next call starts a new one). It deletes screenshots after 24 hours or beyond 512 MiB.
- **Driver** (`driver.mjs`, about 700 lines, no dependencies besides Playwright): a persistent Chromium context per
  project, viewport presets (mobile emulation reopens the same profile), a route that blocks top-level navigation outside
  the allowed origins, and ring buffers of the last 1000 console and network entries plus the last 200 response bodies.
  It saves each screenshot as PNG on the device and returns PNG, or JPEG at falling quality when the PNG exceeds the
  budget, or only the path when even that does not fit. A layout inspector reports per element its box, visibility,
  whether another element covers it, overflow, key computed styles, and horizontal overflow of the page.
- **CLI**: `fr agent share --allow-browser [--browser-origin URL]...`; `fr agent browser install` (Playwright 1.66.0
  exactly, into `~/.fullrepo-agent/browser`, Chromium into Playwright's shared cache) and `fr agent browser status`.
  `fr agent status` and `list_runners` show the `browser` flag.

### Decisions

- **Native sessions only.** The owner wants to develop on their own machine. The native agent already has sessions,
  authorization, audit and the dev server (as a native command), so the browser is one more job type and no new runner
  kind. A sandboxed browser for untrusted work would need Chromium inside the sandbox image and is not built.
- **Playwright through a small driver**, no browser engine and no framework of our own. Node is required on the device,
  which is normal for web development. Playwright is pinned to the release the driver was tested with.
- **No AI Hub component** is used. The plan's earlier "reuse AI Hub's browser-runner" entries are replaced.
- **Loopback by default.** The AI can open the project's own local servers; other origins only when the owner lists
  them. This keeps the browser from becoming a general web client for the AI with the owner's network position.
- **Own profile per project, persistent.** Logins into the app under development survive sessions; the owner's own
  browser profile and cookies are never touched.
- **Content-only results** for every browser tool (S4.0 decision), with the JSON text first so the model has the facts
  even when it cannot see the picture.

## MCP tools

| Tool | Main arguments | Result |
| --- | --- | --- |
| `browser_navigate` | `url` \| `reload` \| `back` \| `forward`, `viewport`, `waitUntil`, `screenshot`, `fullPage` | URL, title, viewport, HTTP status, new console errors and failed requests (counts and examples), optional picture |
| `browser_screenshot` | `viewport` (`desktop` 1280×800, `tablet` 820×1180, `mobile` 390×844, `WxH`), `fullPage` (≤ 8000 px), `format`, element target | Picture plus its device path, size and format |
| `browser_inspect` | `mode` `aria` \| `text` \| `html` \| `layout`, `selector`, `limit`, `maxBytes` (≤ 128 KiB) | Text, or per element box, visibility, `coveredBy`, `overflowing`, styles; page overflow |
| `browser_interact` | `action`, target (`selector`, `role`+`name`, `label`, `placeholder`, `testId`, `text`, `index`), `value(s)`, `key`, `x`/`y`, `ms`, `screenshot` | New console errors and failed requests, optional picture |
| `browser_console` | `after`, `levels`, `limit` | Entries with `seq`, level (`pageerror` and `blocked` included), text, source; `nextAfter` |
| `browser_network` | `after`, `failedOnly`, `urlContains`, `types`, `headers`, `bodyOf`, `maxBytes` | Requests with status, type, time, failure; redacted headers; one bounded body |
| `browser_close` | none | Closes the browser; the profile stays |

Tool count with runners on: 62 → 69. Error codes added: `browser_not_installed`, `browser_busy`, `browser_closed`,
`browser_timeout` (driver did not answer), `action_timeout` (an element did not appear), `browser_error`,
`origin_not_allowed`, `not_found`.

## Security

What protects the device is the same as for native commands: authorization, not isolation.

- Off unless the device's owner allows it per project (`--allow-browser`); both server and device check.
- Only the session's owner, with `push` on the repository, on their own device; another user gets `workspace_not_found`
  (tested).
- Top-level navigation is limited to loopback and listed origins, checked on the device for the requested URL and for
  every later navigation (links, redirects, scripts); refused ones are logged as `blocked`. `file:`, `javascript:` and
  other schemes are refused by the server too (tested). Resources a page loads (images, scripts, fetches) are not
  restricted, so a page under development can still reach the internet as it would in the owner's own browser.
- Chromium runs as the device account in a separate profile; it is not a sandbox. Downloads and service workers are off.
- Credential-looking header values and query parameters are replaced on the device; the server redacts known credential
  shapes in all returned text (not in image data). Typed text is audited by size only.
- Large artifacts stay on the device (0600 files in a 0700 directory) and are pruned; only bounded answers travel.

## Tests (this Mac, 2026-12-13)

With the Docker test PostgreSQL (`fullrepo-test-pg`) and Playwright 1.66.0 in the scratchpad
(`FULLREPO_AGENT_BROWSER_DIR`):

| Command | Result |
| --- | --- |
| `cargo test -p fullrepo-server --test native` | **8/8 passed**, including the new `a_browser_on_the_device_finds_a_visual_fault_and_verifies_the_fix` (≈15 s) and the 7 S3.1 tests unchanged |
| `cargo test -p fullrepo-server --test workspaces` | 15 passed, 11 ignored (container tests for Linux). One run failed one test with an HTTP connection error under parallel load; it passed alone and in two full reruns |
| `cargo test -p fullrepo-runner --features agent --lib` | 24 passed (new: screenshot pruning, origin normalization, embedded driver, protocol flag) |
| `cargo test -p fullrepo-server --lib browser` | 2 passed (argument checks per operation, redaction leaves image data alone) |
| `cargo clippy -p fullrepo-server -p fullrepo-runner -p fullrepo-cli --all-targets` | Clean, except one warning in `tests/native.rs` from before this branch |
| `fr agent browser install` / `status` on an empty agent home | Installed Playwright 1.66.0, found Chromium 160 (`chromium-1259`) |

The end-to-end test runs the acceptance scenario without a model, through MCP:

1. It starts the dev server as a native command and opens it with `browser_navigate` plus a screenshot. Checked: status
   200, 2 console errors, 1 failed request, a 1280×800 PNG image block, no `structuredContent`, and a picture identical
   to the file kept on the device.
2. `browser_inspect aria` shows a normal button. `layout` shows text and background both `rgb(255, 255, 255)`.
3. `browser_console` shows both errors. `browser_network failedOnly` shows the 404 with redacted headers, and `bodyOf`
   returns its body.
4. A mobile screenshot, and layout reports `horizontalOverflow: true`.
5. `edit_workspace_file` on `styles.css`, then `browser_navigate reload` with a screenshot. The viewport stays mobile,
   the overflow is gone, and on desktop the button background is `rgb(79, 70, 229)`.
6. It clicks by role and name, takes an element screenshot and a full-page one. A missing element gives
   `action_timeout`.
7. Refusals: `https://example.com` gives `origin_not_allowed`, `file:` gives `invalid_request`, a project without a
   browser gives `not_authorized`, another user's token gives `workspace_not_found`.
8. Chromium runs with the project's profile. After `destroy_workspace` it is gone within 15 s.

Pictures returned by the MCP tools in that run: [deploy/s4-acceptance/evidence/](../deploy/s4-acceptance/evidence/)
(desktop and mobile before and after, one element).

Not tested in this first round (see [Final checks](#final-checks-before-deployment) for what followed): Intel macOS,
headed mode, `tablet`, sites that need `--browser-origin`, behaviour under a real ChatGPT conversation.

## Acceptance in ChatGPT (owner, after a deploy you approve)

[deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md](../deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md). In short: the demo app
([demo-app/](../deploy/s4-acceptance/demo-app/)) is shared from the Mac with `--allow-exec --allow-browser`. In a new
conversation ChatGPT starts its dev server and takes desktop and mobile screenshots. **Before reading any file** it must
say what is wrong: a button without a visible label, and pricing cards overflowing on mobile. Then it fixes
`styles.css`, reloads, and confirms the fix from new screenshots. The faults show in the picture but not in the page's
text or accessibility tree, so a correct description before reading the source shows that the model saw them.

What the deploy involves: server image from this branch (no migration, no configuration change; 7 new tools, so the
ChatGPT connector needs a **Refresh**), and `fr` from this branch on the Mac with `fr agent browser install`.

## Production acceptance result (owner, 2026-12-13): PASS

Run by the owner in an ordinary ChatGPT Plus conversation against production (`d028c90`, 0.3.0), with the Mac's agent on
0.3.0. Reported by the owner; recorded here as given.

| Check | Result |
| --- | --- |
| MCP tools | All 69 tools verified in the conversation (connector refreshed) |
| Visual development scenario | **10/10 PASS** |
| Screenshots reach the model | Actual desktop and mobile screenshots were visible to ChatGPT |
| Faults seen before reading source | ChatGPT named the invisible CTA text and the horizontal mobile overflow **before** reading any file |
| Fix and visual verification | CSS corrections applied and verified from new screenshots |
| Mobile layout | Viewport width and document scroll width both 390 px after the fix |
| Console and network | Inspection found the announcement API 404 |
| Clean-up | Browser, dev server and native session closed |
| Source kept | Corrected source files preserved on the device |
| Intentional API error | Diagnosed, deliberately not fixed (not part of the task) |

## Final checks before deployment

The owner asked for focused checks of the remaining gaps before deploying. They changed the design in one place.

**The origin boundary had a hole, now closed.** Playwright's request routing does not see the later hops of a
redirect. A page on loopback that redirected to another origin made that request; the guard after navigation left the
page at once, but the request had gone out (counted by the test server). The driver now also gives the browser a proxy
it must use for everything that is not loopback. The proxy runs inside the driver and lets through only listed origins,
so redirect hops, subresources, frames, fetches and WebSockets of any origin are covered at the network level, for
every engine. Request routing (for clear `blocked` log entries) and the guard after navigation stay as further lines.
Subresources, which the first version deliberately did not restrict, are now restricted like everything else (a CDN
must be listed with `--browser-origin`).

**Engines.** On the owner's request, `browser_navigate` takes `engine` (`chromium` default, `firefox`, `webkit`); all
other tools work unchanged with each. Profiles are per project and engine. Firefox and WebKit are installed only on
request (`fr agent browser install --engine …`). No desktop browser is used or needed. No new MCP tool (still 69).

New test `browser_forms_origin_boundary_redaction_cleanup_and_engines` (`tests/native.rs`, test application
`tests/fixtures/browser-app.mjs`, which counts every request per host). It runs through MCP with the real agent:

| Check | What is verified | macOS 27 arm64 | Linux x86_64 |
| --- | --- | --- | --- |
| Form actions | `fill`, `type` (key by key), `select`, `check`, `uncheck`, `click`, `wait`; the page's own result `name=Ada Lovelace;notes=hello there;plan=team;terms=yes` | pass | pass |
| Origin boundary | Direct URL to another origin refused (`origin_not_allowed`); redirect out of loopback ends on `about:blank`; redirect within loopback works; image, script, iframe, fetch and WebSocket to the other origin blocked and logged; **the test server received 0 requests for the other origin**; the loopback WebSocket works | pass | pass |
| Redaction | `Authorization`, `Cookie`, `Set-Cookie`, `X-Api-Key`, `X-Session-Id`, `X-Auth-Token` → `[redacted]`; `token=` and `code=` query values redacted, `user=` kept; 7 planted secrets and a GitHub token absent from network, body and console answers and from the page text returned | pass | pass |
| Cleanup and retention | Screenshot file 0600 in a 0700 directory; with idle and retention shortened to 4 s, the browser process ends and the screenshot is deleted by the agent's reaper; the next call opens it again; `fr agent end-sessions` and stopping the agent each end the browser process | pass | pass |
| Engines | Same tools with `engine` webkit (macOS) and firefox + webkit (Linux): page, mobile viewport, picture; a profile per engine; an unknown engine is refused | WebKit pass; Firefox `browser_unavailable` (below) | Firefox pass, WebKit pass |

Engine smoke tests at driver level (redirect, subresources, WebSockets, form, mobile picture), each engine and
switching chromium → firefox → webkit → chromium in one session: all pass on Linux. On macOS Chromium and WebKit pass;
Playwright 1.66's Firefox exits at start on macOS 27 ("Could not find profile folder", also when launched by Playwright
alone and outside any sandbox), so FullRepo answers `browser_unavailable` there. WebKit sends even loopback traffic
through the proxy and writes WebSocket upgrades as `GET ws://…`; the proxy handles both.

Linux run: host `lifehub` (shared production host), run ID `frs4-20261213-b7k2`, only resources named after it, test
container in the loopback-only network namespace of its own PostgreSQL container, as an unprivileged user, browsers in
`mcr.microsoft.com/playwright:v1.66.0-noble` (pulled for the run and removed after). `fr agent browser install
--engine chromium --engine firefox --engine webkit` worked there and `status` found all three. Afterwards the host's
containers, images, volumes, networks and users were identical to before. Script:
[run-linux.sh](../deploy/s4-acceptance/run-linux.sh); evidence:
[evidence/linux/](../deploy/s4-acceptance/evidence/linux/). The demo-app test needs `python3`, which that image lacks;
it ran on macOS only.

Final runs on macOS at the merged commit: both browser tests pass (18 s, 45 s), the tool list test (69 tools, browser
tools without `outputSchema`) passes, runner unit tests 24/24, server browser unit tests 2/2, clippy clean apart from
the older `tests/native.rs` warning. Unrelated suites were not repeated, sandbox images not rebuilt.

## Limits and open points

- Windows: `fr agent` is not built there (unchanged).
- One browser per project at a time (`browser_busy` for a second session of the same project).
- Pictures are bounded by the MCP response limit (default 256 KiB: up to about 174 KB of image). A full page is cut at
  8000 px; a picture that cannot be made to fit is kept on the device and only its path is returned.
- Console and network keep the last 1000 entries each per browser, and bodies for the last 200 responses.
- Mobile emulation is Chromium with a phone viewport, touch and user agent, not Safari.
- Whether other clients forward MCP images to their model's vision is client-specific. Claude Code was not checked here.
- Firefox does not start on macOS 27 with Playwright 1.66 (a Playwright/Firefox issue); Chromium and WebKit do.
- A listed non-loopback origin goes through the driver's proxy; that forwarding path was not exercised (the test
  environments have no network). Denial was tested.

## Files

- Agent: `cli/crates/fullrepo-runner/src/browser.rs`, `src/browser/driver.mjs` (new); `native.rs`, `agent.rs`,
  `protocol.rs`, `identity.rs`, `lib.rs`.
- CLI: `cli/crates/fullrepo-cli/src/agent.rs` (`share` flags, `fr agent browser`, status).
- Server: `src/runners/workspaces/browser.rs` (new), `runners/workspaces.rs`, `runners.rs`, `mcp/tools.rs`,
  `mcp/tools/workspace.rs`.
- Tests: `tests/native.rs`, `tests/workspaces.rs`.
- Acceptance: `deploy/s4-acceptance/` (demo app, ChatGPT procedure, evidence); S4.0 test C evidence
  `deploy/s4.0-acceptance/evidence/03-chatgpt-test-c.txt`.
- Docs: this report, [AI-CODING-S4.0-REPORT.md](AI-CODING-S4.0-REPORT.md), [NATIVE-AGENT.md](NATIVE-AGENT.md#browser),
  [MCP.md](MCP.md), [AI-CODING-PLAN.md](AI-CODING-PLAN.md), [AI-CODING-THREAT-MODEL.md](AI-CODING-THREAT-MODEL.md),
  [AI-CODING-MCP-COMPATIBILITY.md](AI-CODING-MCP-COMPATIBILITY.md), `ROADMAP.md`.

## Deployment (2026-12-13)

| Item | Result |
| --- | --- |
| Merge | `feat/s4-browser` into `main` without fast-forward: `d028c90`, pushed normally (`9cd12ce..d028c90`). `feat/modern-ui` and `feat/workbench-design` not included (`web/` unchanged) |
| Before | Host 66 % disk (134 GB free), load ≈ 13–20 from other projects; `fullrepo-server` healthy on `19aa002dbe35` (`35a812c`, S4.0b diagnostic, 0.2.0); 64 containers snapshotted |
| Image | Built on the host from `git archive d028c90`, `FULLREPO_BUILD_VERSION=0.3.0`, `FULLREPO_BUILD_COMMIT=d028c9098f02`: `fullrepo:d028c90` = `abc5a63a0063` |
| Backup | `backups/fullrepo-20261213T080628Z-pre-d028c90/`: `database.dump` (84.7 MB, 52 table-data sections) and `blobs.tar.gz` (456.6 MB), `sha256sum -c` OK |
| Switch | `fullrepo:prev` = `19aa002dbe35` (`35a812c`), `latest` = `abc5a63a0063`, `docker compose up -d --no-deps --no-build --force-recreate server`. **Downtime 3.0 s** (0.1 s probes of `/healthz`: last 200 before to first 200 after) |
| After | healthy, 0 restarts, 0 error lines; `/api/version` 0.3.0 `d028c9098f02`; `/healthz`, `/login` 200; anonymous `/api/auth/self`, `/api/runners`, `POST /mcp` 401; runner WebSocket 101; `/api/downloads` 200. Only `fullrepo-server` changed among the 64 containers. No migration, no configuration change |
| Release | 0.3.0 (stable) built on the Mac with `release/build.sh 0.3.0 --clean` (5 platforms + VSIX 0.5.0, verified), published with `fullrepo-release publish` to `downloads`; `latest` stable and beta = 0.3.0; 0.2.0 unchanged (7 artifacts) |
| Mac | `fr self-update`: 0.2.0 → 0.3.0, SHA-256 verified, `fr.previous` kept. Agent identity key, agent configuration and CLI credentials byte-identical before and after (SHA-256). `fr agent browser install`: Playwright 1.66.0, Chromium ready. Acceptance project `s4-browser-demo` shared (exec, browser); agent started, connected with 0.3.0; the server records `browser.op` and the project flags |
| MCP | Tool count of the deployed commit: 69 (runners on), asserted by its test. A live `tools/list` and a native session through production MCP were **not** run: minting a temporary AI token directly in the production database (the S4.0b method) was blocked by this session's permission policy. The connector refresh in ChatGPT shows the live list |
| Rollback | `docker tag fullrepo:prev fullrepo:latest && docker compose up -d --no-deps --no-build --force-recreate server` (back to `35a812c`); no database restore needed (no migration). Release: `DELETE /api/repositories/downloads/releases/0.3.0/publish`; Mac: `fr self-update --rollback`. Data: the backup above |

Known cosmetic issue in 0.3.0: the help line of `fr agent browser` still says "install Playwright's Chromium"; the
`install` subcommand's help names all engines.
