# AI Coding: S4 report, browser and visual development

Date: 2026-12-13. Branch `feat/s4-browser` (worktree `../FullRepo-s4`). **Not merged, not deployed.** S5 not started.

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
| Real ChatGPT acceptance scenario | **Prepared, not run**: [CHATGPT-ACCEPTANCE.md](../deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md); needs a deploy you approve |
| Linux device | Not tested (code is not macOS-specific; Chromium needs system libraries there) |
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

Not tested: Linux and Intel macOS devices, headed mode, `tablet`, the `fill`/`type`/`select`/`check` actions end to end
(the demo page has no form), sites that need `--browser-origin`, behaviour under a real ChatGPT conversation.

## Acceptance in ChatGPT (owner, after a deploy you approve)

[deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md](../deploy/s4-acceptance/CHATGPT-ACCEPTANCE.md). In short: the demo app
([demo-app/](../deploy/s4-acceptance/demo-app/)) is shared from the Mac with `--allow-exec --allow-browser`. In a new
conversation ChatGPT starts its dev server and takes desktop and mobile screenshots. **Before reading any file** it must
say what is wrong: a button without a visible label, and pricing cards overflowing on mobile. Then it fixes
`styles.css`, reloads, and confirms the fix from new screenshots. The faults show in the picture but not in the page's
text or accessibility tree, so a correct description before reading the source shows that the model saw them.

What the deploy involves: server image from this branch (no migration, no configuration change; 7 new tools, so the
ChatGPT connector needs a **Refresh**), and `fr` from this branch on the Mac with `fr agent browser install`.

## Limits and open points

- Windows: `fr agent` is not built there (unchanged).
- One browser per project at a time (`browser_busy` for a second session of the same project).
- Pictures are bounded by the MCP response limit (default 256 KiB: up to about 174 KB of image). A full page is cut at
  8000 px; a picture that cannot be made to fit is kept on the device and only its path is returned.
- Console and network keep the last 1000 entries each per browser, and bodies for the last 200 responses.
- Mobile emulation is Chromium with a phone viewport, touch and user agent, not Safari.
- Whether other clients forward MCP images to their model's vision is client-specific. Claude Code was not checked here.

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
