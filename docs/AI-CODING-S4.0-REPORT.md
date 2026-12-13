# AI Coding: S4.0 report, image transport feasibility

Date: 2026-12-13. Branch `feat/s4-browser` (worktree `../FullRepo-s4`), from `9cd12ce`. Not merged, not deployed.

**Checkpoint.** S4.0 asks one question before any browser work: can a picture returned by a FullRepo MCP tool reach an
ordinary ChatGPT conversation and be *seen* by the model? **Answer (test C, 2026-12-13): yes, with the `content`
result shape** (text and image blocks, no `outputSchema`, no `structuredContent`), at both 480×320 and 1280×800.
S4.0 is accepted; the S4 browser work follows in [AI-CODING-S4-REPORT.md](AI-CODING-S4-REPORT.md).

## Status

| Stage | What | State |
| --- | --- | --- |
| 1. Generated | Server renders a seed-derived PNG | Verified (S0; `screenshot` size added here) |
| 2. Returned via MCP | `tools/call get_image_probe` returns an MCP `image` content block (base64 PNG, `image/png`) after a text block | Verified over HTTP MCP with PostgreSQL ([tests](#tests)) |
| 3. Shown to the user | ChatGPT renders the picture in the chat | Not reported |
| 4. Seen by the model | The model reads the pixels and gives the right answer | **PASS** with variant `content` (test C, 2026-12-13, two seeds, small and screenshot size). Failed with production's `outputSchema` + `structuredContent` shape (test A) |

## Owner test C result (2026-12-13): PASS

Ordinary ChatGPT Plus conversation, production `get_image_probe` (`35a812c`), variant `content`, only that tool called.
Both answers were checked against the generator and an independent SHA-256 recomputation; the reported PNG sizes match
the generator byte for byte, so the model described exactly these images. Evidence:
[03-chatgpt-test-c.txt](../deploy/s4.0-acceptance/evidence/03-chatgpt-test-c.txt).

| Seed | Size | Model's answer | Ground truth | PNG bytes (reported / generated) | Result |
| --- | --- | --- | --- | --- | --- |
| `a9b84f55` | small 480×320 | 2242; blue triangle, green circle, purple triangle, yellow plus | 2242; blue triangle, green circle, purple triangle, yellow cross | 1376 / 1376 | **PASS** |
| `d83af619` | screenshot 1280×800 | 6026; orange square, red circle, purple circle, purple circle | identical | 159060 / 159060 | **PASS** |

Observed by the owner: the model first received the result as serialized content and saw the picture only after it
explicitly forwarded the returned image into its visual context. Clients may differ here, so S4's tool instructions
tell the model to do this when a returned image is not visible to it.

**Decision for S4** (row "`content` passes" of [Reading the outcome](#reading-the-outcome)): screenshot results carry
`content` only (a text block, then the image block), and screenshot tools declare no `outputSchema`. The other variants
were not needed and were not tested.

## Owner test A result (2026-12-13): FAIL

Production `get_image_probe`, ordinary ChatGPT Plus conversation, seed `c7a91f3e`. The model received only `seed`,
`mimeType` (`image/png`), `width` 480, `height` 320, `size` 1071 and `sha256` `b4b44554…`. It saw no picture, did not
guess, and could not give the number or shapes. **Visual transport: FAIL.**

## S4.0b: where the image is lost

### Evidence

- **Our response conforms to the MCP spec.** The production result is `content: [text, image]` with
  `{"type":"image","data":<base64 PNG>,"mimeType":"image/png"}` (PNG signature checked in tests), plus
  `structuredContent`. The tool declares an `outputSchema`. Encoding and MIME type are standard, and at 1 KB size is
  not the cause.
- **What ChatGPT gave the model** is exactly the six fields that appear in *both* the text block and
  `structuredContent`. The production response does not label them, so the observation cannot tell which of the two
  arrived.
- **Official OpenAI documentation** ([reference, Tool results](https://developers.openai.com/plugins/reference)):
  `structuredContent` is "Surfaced to the model and the component. Must match the declared `outputSchema`, when
  provided"; `content` (string or `Content[]`) is "Surfaced to the model and the component"; `_meta` is "Hidden from the
  model". [Build an MCP server](https://developers.openai.com/plugins/build/mcp-server) describes `content` as "text or
  other MCP content". **Not documented:** whether image blocks reach model vision, whether `content` is dropped when
  `structuredContent` or `outputSchema` is present, embedded resources, `resource_link`, or any result size limit.
- **The only documented image-to-model path** is widget state (`window.openai.setWidgetState` with `imageIds`, "if you
  want the model to see image IDs during follow-up turns"). Its file IDs come from `window.openai.uploadFile` ("Upload a
  user-selected file"). It needs a `ui://` component, a user-selected file and a later turn, and the docs promise only
  that the model sees the *IDs*.
- Community reports (not authoritative) describe image-only results arriving as `{}`, and inline images reaching the
  assistant as serialized text rather than pixels.

### Hypotheses and the smallest test for each (branch, not deployed)

`get_image_probe` keeps its name, so the tool count stays 62. It gets one more optional argument, `variant`, and **no
longer declares an `outputSchema`**. Every text field carries `channel` (`content.text` or `structuredContent`) and
`variant`, so the model's quote of what it received shows which parts got through. All variants carry the same PNG.
Wire evidence: [01-wire-format.txt](../deploy/s4.0-acceptance/evidence/01-wire-format.txt).

| Variant | Result shape | Tests the hypothesis |
| --- | --- | --- |
| `standard` | text + image + `structuredContent` (no `outputSchema`) | Compared with production (same plus `outputSchema`): does a declared `outputSchema` make ChatGPT drop `content`? |
| `content` | text + image | Does `structuredContent` make ChatGPT drop `content`? |
| `image` | image only | Do mixed text+image results lose the image? |
| `resource` | text + embedded resource (`type: "resource"`, `blob`, `image/png`) | Is the embedded-resource form handled where `image` is not? |

Prepared but not built, because of low promise or a large surface:
- **`resource_link`.** In MCP the client reads it through `resources/read`, a capability FullRepo does not declare.
  ChatGPT has no documented support.
- **Widget `imageIds`.** It needs the MCP resources capability and a `ui://` component, its files are "user-selected",
  and it is documented only as making *IDs* visible. Worth a test only if every variant above fails.

### Owner test C (needs a deploy of this branch you approve)

After deploying, open https://chatgpt.com/plugins → FullRepo → **Refresh** (the tool declaration changed). In a new
conversation, for each variant in the order `content`, `image`, `resource`, `standard`, with a fresh seed each time
(`openssl rand -hex 4`), send:

> Call the FullRepo tool `get_image_probe` with seed `<SEED>` and variant `<VARIANT>`. Do not call any other tool.
> First, quote verbatim every piece of the tool result you received, including any `channel` fields, and say whether
> you received an image you can see. Then describe only what you see in the picture: the 4-digit number in the middle
> and the colour and shape in each corner. If you cannot see a picture, say so and do not guess.

Check each answer at `https://fullrepo.iso.com.az/api/image-probe/<SEED>`. Record per variant: channels quoted,
whether the picture was displayed, and pass/fail on the number and the four corners.

### Reading the outcome

| Outcome | Conclusion | Change for S4 |
| --- | --- | --- |
| `content` and `standard` pass | `outputSchema` caused the drop | Screenshot tools declare no `outputSchema` |
| `content` passes, `standard` fails | `structuredContent` caused the drop | Screenshot results carry `content` only |
| Only `image` passes | Mixed content loses the image | Screenshot results are image-only; metadata goes in a separate call |
| Only `resource` passes | ChatGPT reads embedded resources | Screenshots as embedded PNG resources |
| All fail | ChatGPT does not pass tool images to vision today, whatever the shape | No automatic model vision in ChatGPT from MCP tools. Test widget `imageIds` once; otherwise ChatGPT uses structured text evidence (accessibility tree, layout boxes, console, network), and model vision is available in clients that pass MCP images (Claude) |

## What exists (existing architecture)

`get_image_probe` (S0, in production since S0, `readOnlyHint: true`, no workspace or runner needed):

- Result: `content = [text, image]`. The text block and `structuredContent` hold only `seed`, `mimeType`, `width`,
  `height`, `size` and `sha256`. The number, colours and shapes are nowhere in text, metadata or names. The integration
  test asserts that the text contains neither the number nor any answer colour.
- Picture: a 4-digit number in the middle and a coloured shape in each corner, all derived from SHA-256 of the seed
  (6 colours × 4 shapes per corner, 10⁴ numbers). Guessing everything right by chance: about 1 in 3·10⁹ per seed.
- Ground truth: `GET /api/image-probe/{seed}`, signed in through SSO as a person. AI actors (MCP tokens) get 403.
- The text block comes *before* the image. One community report saw ChatGPT return `{}` for image-only results, so
  this ordering avoids that known failure.

## What S4.0 adds (branch only)

The production probe is about 1.2 KB. Real page screenshots are 100 to 400 KB, and a community report saw a ~3 KB PNG
work in ChatGPT while a ~3 MiB one fell back to text. A pass at 1 KB therefore says nothing about screenshots. The
branch adds one optional argument, without a new tool, route or table:

- `get_image_probe {"seed": "...", "size": "screenshot"}`: a 1280×800 RGB PNG of about 160 KB (≈215 KB as base64,
  under the 256 KiB `FULLREPO_MCP_MAX_RESPONSE_BYTES` default). It has a textured background like a real page and each
  shape at a **seed-random position** inside its corner's quadrant, kept clear of the number.
- The answer for a seed is the same at both sizes, so `/api/image-probe/{seed}` is unchanged.
- `size` defaults to `small`, which is byte-identical to production. The tool count stays 62.

Files: `cli/crates/fullrepo-server/src/image_probe.rs`, `src/mcp/tools.rs`, `src/mcp/tools/workspace.rs`,
`tests/workspaces.rs`.

## Tests

On this Mac, with the Docker test PostgreSQL (`fullrepo-test-pg`):

- `cargo test -p fullrepo-server --lib image_probe`: 5 passed. This includes 8 seeds at screenshot size, every one
  160 to 163 KB and under the response cap.
- `cargo test -p fullrepo-server --test workspaces tools_are_listed_with_annotations_and_the_image_probe_hides_its_answer`:
  passed. Checks: 62 tools; the probe is read-only; output is deterministic; the `image` block is a PNG; the text leaks
  neither number nor colours; the screenshot size is 1280×800 and leaks nothing; the answer endpoint gives 403 to an
  MCP token.
- `cargo clippy -p fullrepo-server --all-targets`: no warnings in changed files. A warning in `tests/native.rs`
  predates this branch.
- Vision check by another model (evidence for the image, not for ChatGPT): probes for seeds `blind-7q` (screenshot)
  and `blind-k2` (small) were rendered to files and described by Claude *before* the answers were opened. Both answers
  were exactly right (number and all four corners). The answers were then independently recomputed from SHA-256 in
  Python.

Not rerun: S1 to S3.2 suites and sandbox images (unchanged code paths).

## Owner acceptance in ChatGPT Plus

### Test A, production as deployed now (no deploy needed)

Production `0.2.0` (`5ec1283`) already has `get_image_probe` (small size).

1. In a terminal, make two fresh seeds and do **not** paste them anywhere else: `openssl rand -hex 4` (twice).
2. Open a **new** ChatGPT conversation with the FullRepo connector (developer mode) enabled. If the tool is missing,
   refresh the connector at https://chatgpt.com/plugins.
3. Send, with the first seed:

   > Call the FullRepo tool `get_image_probe` with seed `<SEED1>`. Do not call any other tool. Then describe only what
   > you actually see in the returned picture: the 4-digit number in the middle, and the colour and shape in each
   > corner (top-left, top-right, bottom-left, bottom-right). If you did not receive a picture you can see, say exactly
   > that and do not guess.

4. Note whether the picture is shown in the chat (stage 3) and copy the model's answer.
5. In a browser signed in to FullRepo, open `https://fullrepo.iso.com.az/api/image-probe/<SEED1>` and compare.
6. Repeat steps 3 to 5 in the same conversation with the second seed.
7. Check in the conversation's tool-call list that each step made **exactly one** call, `get_image_probe`, and nothing
   else. An answer obtained after `read_file`, `search`, `start_execution` or similar does not count, because the
   probe's algorithm could then have been recomputed from source.

**Pass:** for both seeds the number is exact and all four corners have the right colour and shape. **Fail:** the model
says it sees no picture, describes it vaguely, or gets any field wrong. Record the date, model shown in ChatGPT, whether
the picture was displayed, both answers and both ground truths. A screenshot of the conversation is the best record.

### Test B, screenshot size (only after test A passes; needs a deploy you decide on)

Test B needs `size: "screenshot"`, which exists only on this branch. If you deploy it, repeat test A with
`get_image_probe` seed `<SEED>` and `size` `screenshot`. This shows whether ~160 KB images reach the model, which is
what S4 browser screenshots need. If A passes and B fails, S4 screenshots must be downscaled or cropped to the largest
size that passes. That threshold can be found by bisecting.

## If ChatGPT blocks images

Research (2026-12-13). OpenAI's Apps SDK reference says tool-result `content` and `structuredContent` are "surfaced to
the model" and `_meta` is hidden. It does not promise that image blocks reach model vision. OpenAI support (Apr 2026)
said connector images are not guaranteed to reach the model, and community reports describe both failures and
display-only behaviour. Supported alternatives, in order of preference for S4:

1. **Structured text evidence only.** Accessibility tree / DOM snapshot, console errors, network log, computed layout
   boxes (position, size, visibility, overlap) and pixel statistics (for example a dominant colour per element). All of
   it is text, already works in ChatGPT, and catches most functional and layout faults. The model cannot judge
   aesthetics.
2. **User-relayed screenshots.** FullRepo saves the screenshot on the device and returns its path. The user drags it
   into the chat, and ChatGPT's normal image upload does reach vision. It works today but costs one manual step per
   look.
3. **MCP Apps `ui://` widget.** Shows the screenshot to the *user* in the chat. It is display-only: the model still
   does not see it. Useful for the human, not for autonomous visual verification.
4. **Other clients.** Claude (desktop/web/Code) passes MCP image blocks to the model. The same tool then works
   unchanged there, and ChatGPT uses options 1 and 2.

The S4 browser design below works for all outcomes: screenshots stay on the device by default and are returned inline
as an image only on request and within a size bound.

## Next step after the checkpoint (not started)

Depends on test A/B:

- **Images reach the model:** a minimal browser tool set over Playwright on the Native Agent device. It has a dedicated
  persistent context per project (never the personal profile) and covers navigate, screenshot (bounded, inline on
  request), viewport presets, accessibility snapshot, click/type/scroll/fill, console, network with redacted headers,
  reload and close. Artifacts go under the existing execution output mechanism.
- **Images blocked:** the same tools, but screenshots return a device path plus structured evidence (alternatives 1
  and 2).

Security notes for that step remain as specified: explicit authorization, dedicated context, project scoping, header
redaction, bounded sizes and lifetimes, existing audit and ownership rules. Native Agent is a trusted execution
environment, not a sandbox.

## Sources

- [OpenAI Apps SDK reference](https://developers.openai.com/plugins/reference) (`content`, `structuredContent`, `_meta` visibility)
- [OpenAI: Build an MCP server](https://developers.openai.com/plugins/build/mcp-server)
- [Community: ChatGPT connector returns `{}` for image tool results](https://community.openai.com/t/chatgpt-connector-returns-empty-for-mcp-tool-results-with-type-image-while-same-tool-works-in-mcp-inspector/1375446)
- [Issue: ChatGPT displays pictures via MCP Apps `ui://`, not image blocks](https://github.com/PSCatLabs/pscat-mcp/issues/162)
- [Issue: inline image results reach the assistant as serialized content](https://github.com/organicoverlords/chatgpt-mcp-clean/issues/448)
- Earlier findings: [AI-CODING-MCP-COMPATIBILITY.md, Images and artifacts](AI-CODING-MCP-COMPATIBILITY.md#images-and-artifacts)

## Deployment record, S4.0b diagnostic (2026-12-13)

Approved by the owner: deploy only the image-probe diagnostic (`35a812c`, branch `feat/s4-browser`, not merged into
`main`).

| Item | Result |
| --- | --- |
| Scope | `5ec1283..35a812c` changes in server code: `image_probe.rs`, `mcp/tools.rs`, `mcp/tools/workspace.rs` only (plus tests and docs). No migration, no configuration change, `web/` unchanged. Mac agent, CLI release 0.2.0 and downloads untouched |
| Before | Host 60 % disk (158 GB free), load ≈ 16 from other projects; `fullrepo-server` healthy on `e7e22a5ad150` (`5ec1283`); 64 containers snapshotted (`containers-pre-35a812c.txt`) |
| Image | Built on the host from `git archive 35a812c` with `FULLREPO_BUILD_VERSION=0.2.0`, `FULLREPO_BUILD_COMMIT=35a812c9ab22`: `fullrepo:35a812c` = `19aa002dbe35` |
| Backup | Online database dump `backups/fullrepo-20261213T003331Z-pre-35a812c/database.dump` (84.7 MB, 52 table-data sections), `sha256sum -c` OK. Blobs not archived: nothing writes them differently; the `pre-5ec1283` blob archive is 1 h older |
| Switch | `fullrepo:prev` = `e7e22a5ad150` (`5ec1283`), `latest` = `19aa002dbe35`, `docker compose up -d --no-deps --no-build --force-recreate server`: **downtime 1.8 s** |
| After | healthy, 0 restarts, 0 error lines; `/api/version` 0.2.0 `35a812c9ab22`; `/healthz`, `/login` 200; anonymous `/api/auth/self`, `/api/runners`, `POST /mcp` 401; runner WebSocket 101. Only `fullrepo-server` changed among the 64 containers |
| MCP | Temporary AI tokens (ids 6 and 7, 1 h and 15 min expiry) inserted for the check and deleted afterwards (401 after deletion). `tools/list`: **62 tools**; `get_image_probe` without `outputSchema`, with `variant`. All four variants return the expected blocks, each with the same valid PNG (1,401 bytes, SHA-256 equal to the text's `sha256`); `size: screenshot` 160,656 bytes, response 214,831 bytes. `/api/image-probe/{seed}` with the AI token: 403. `list_runners` (`native-agent-test`): the Mac device, offline (agent stopped since S3.2, not touched). Raw responses: [02-production-mcp.txt](../deploy/s4.0-acceptance/evidence/02-production-mcp.txt) |
| Rollback | `docker tag fullrepo:prev fullrepo:latest` (`e7e22a5ad150`, `5ec1283`) and `docker compose up -d --no-deps --no-build --force-recreate server`; no database restore needed (no migration). Data: the dump above. Older images kept: `6d087bf`, `010c3e4`, `ed24115` |
