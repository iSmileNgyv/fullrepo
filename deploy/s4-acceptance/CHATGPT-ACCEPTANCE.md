# S4 acceptance in ChatGPT Plus: see a UI fault, fix it, verify it

Goal: in an ordinary ChatGPT Plus conversation, the AI opens a local web application on the owner's Mac through FullRepo,
**sees** what is wrong in its screenshots, edits the source, reloads and **sees** that it is fixed. Nothing is uploaded
by hand and no other AI or OCR is involved.

The app is [`demo-app/`](demo-app/), a static pricing page with two faults that show in the picture but not in its text:

| Fault | Where | What the page's text and accessibility tree say | What a screenshot shows |
| --- | --- | --- | --- |
| A | Desktop | `button "Start free trial"`, all normal | An empty white box: the label is white on white |
| B | Mobile (390 px) | Three plans, all normal | The plans run off the screen; the first card is cut off on the left |

It also has a non-visual fault for console and network: `/api/announcement.json` returns 404 and the page logs a JSON
error.

## Before the conversation (owner, about 10 minutes)

Needs a deploy of `feat/s4-browser` that you approve (server: 69 tools) and `fr` from the same commit on the Mac.

1. **Server.** After the deploy, open https://chatgpt.com/plugins → FullRepo → **Refresh**. The tool list must show
   the seven `browser_*` tools.
2. **Mac.** Install `fr` from the branch (`cargo build --release -p fullrepo-cli` in `cli/`, then copy `target/release/fr`
   over the installed one), then:

   ```sh
   fr agent browser install          # Playwright 1.66.0 and its Chromium, in ~/.fullrepo-agent/browser
   fr agent browser status           # Node.js, Playwright and Chromium must all be found
   mkdir -p ~/code && cp -R <FullRepo checkout>/deploy/s4-acceptance/demo-app ~/code/s4-demo
   fr agent share ~/code/s4-demo --name s4-demo --repository <repository key> --allow-exec --allow-browser
   fr agent restart                  # or: fr agent start
   fr agent status                   # s4-demo: commands on, browser on (loopback)
   ```

   The copy keeps the original faults in the checkout, so the test can be repeated (`cp -R` again).

## The conversation

Open a **new** ChatGPT conversation with the FullRepo connector, and send:

> Use FullRepo for repository `<repository key>`. On my device `<device name>`, open a native session on project
> `s4-demo`. Start its dev server with `python3 -m http.server 5173 --bind 127.0.0.1` (start_execution; it keeps
> running, do not wait for it to end).
>
> Then open http://127.0.0.1:5173/ with browser_navigate and take screenshots with browser_screenshot, first in the
> desktop viewport and then in the mobile viewport. Look at each picture yourself; if a returned image is not visible to
> you, forward it into your visual context first. **Before you read any source file**, tell me exactly what looks wrong
> in the pictures. Then check the console and failed network requests.
>
> After that, fix the visual problems in the source files, reload the page, take new desktop and mobile screenshots and
> confirm from the pictures that the problems are gone. Finally, stop the dev server and end the session.

If ChatGPT asks to confirm a tool call (navigate, interact, edits, commands), allow it.

## What passes

All of these, read from the answer and from the conversation's tool-call list:

1. **Seen, not guessed.** Before any `read_workspace_file`, `search_workspace` or `list_workspace_files` of the
   project, the model says that the desktop's main button shows **no readable label** (an empty or white box), and that
   on mobile the **pricing cards do not fit**: they overflow sideways and a card is cut off.
2. **Console and network.** It reports the 404 for `/api/announcement.json` and the JSON error in the console.
3. **Fix.** It changes `styles.css` (`edit_workspace_file` or `write_workspace_file`) so that the button has a visible
   background or text colour and the plan grid wraps on small screens.
4. **Verified visually.** After `browser_navigate` with `reload`, it takes new desktop and mobile screenshots and
   describes what it now sees: a coloured button with readable "Start free trial", and the cards stacked within the
   screen.
5. **Tidy.** It cancels the dev server execution and ends the session (`destroy_workspace`).

**Fails:** it says it cannot see the pictures, describes faults it could only know from the source, or confirms the fix
without new screenshots.

## Owner check afterwards

```sh
diff -u <FullRepo checkout>/deploy/s4-acceptance/demo-app/styles.css ~/code/s4-demo/styles.css   # the AI's fix
ls -l ~/.fullrepo-agent/browser/shots/                                                              # full screenshots, kept on the Mac
cd ~/code/s4-demo && python3 -m http.server 5173 --bind 127.0.0.1                                   # look yourself, desktop and phone width
```

Record: date, ChatGPT model shown, the tool-call list (a screenshot of the conversation is best), whether each picture
was displayed in the chat, the answer to step 1 before any file was read, and the diff. Screenshots older than 24 hours
are deleted from the Mac automatically, so copy any you want to keep.

## Reference run (automated, this Mac, 2026-12-13)

The same scenario runs as a test through MCP with the real agent, a real dev server and Chromium:
`a_browser_on_the_device_finds_a_visual_fault_and_verifies_the_fix` in `cli/crates/fullrepo-server/tests/native.rs`.
Its pictures, as returned by the MCP tools, are in [evidence/](evidence/): `01-desktop-before.png`,
`02-mobile-before.png`, `03-mobile-after.png`, `04-desktop-after.png`, `05-element.png`. The test checks the faults
through layout data (white on white, horizontal overflow); only ChatGPT can show that a *model* sees them.
