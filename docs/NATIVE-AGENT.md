# Native agent (`fr agent`): your own machine for your AI clients

Status: S3.1, **experimental, off by default, not deployed**. See the [S3.1 report](AI-CODING-S3.1-REPORT.md) for
what was verified.

The native agent connects a computer or development server you already use to FullRepo. Your AI clients talk to
FullRepo over MCP; the agent, a part of the `fr` CLI, does the authorized work on the machine: it reads, searches and
edits files in the project directories you shared and, only where you allowed it, runs shell commands with the tools
installed there (compilers, Docker, databases, test services). No container engine is needed and nothing is copied: the
AI works on the real directory.

It is the second execution backend of the same runner protocol as the [sandbox runner](RUNNERS.md): same enrollment,
signed jobs, leases, cancellation, key rotation, audit, repository authorization and commit rules. Sandboxes stay
available for untrusted work.

## Native execution is not a sandbox

Read this before allowing commands:

- A native command runs as **your OS account, with all its permissions**. It can read and change every file that account
  can, use its network, its SSH agent, its cloud credentials in `~/.aws`, `~/.kube` and similar, and the Docker socket if
  the account may use it. Anything an AI client asks for, it can do with those permissions.
- The working directory of a command and the shared directory are **not a boundary**: `cd ..` or an absolute path leaves
  them. File *tools* stay inside the shared directory (no `..`, no symbolic links followed), commands do not.
- There is no command denylist; one would not be a security boundary either.
- The agent enforces **no OS restriction** on commands and says so: it reports `restriction:none`. Use a sandbox runner,
  a separate OS account, a VM or a development server without production access for work you do not trust.
- The agent never gives itself administrator rights, does not add you to the `docker` group and passes commands only a
  small environment (`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LC_*`, `TMPDIR`, `TZ`, `SSH_AUTH_SOCK`,
  `XDG_RUNTIME_DIR`, plus what the request names), so tokens in the agent's own environment are not passed on. Files
  stay readable, as said above.

What protects you is authorization, not isolation: commands are off unless you turn them on per project, only you (your
own FullRepo account, through your AI clients' tokens for the repository you shared the project for) can use the device,
every operation is audited, and you can end every session or revoke the device at any moment.

## Requirements

- Linux or macOS. **Windows is not supported yet** (`fr agent` is not built there).
- The `fr` CLI built from `cli/` (`cargo build --release -p fullrepo-cli`).
- A FullRepo server with runners on and native sessions on (below), reachable over HTTPS.

Server (administrator):

| Variable | Default | Meaning |
| --- | --- | --- |
| `FULLREPO_RUNNERS_ENABLED` | `false` | Runners at all ([RUNNERS.md](RUNNERS.md#server-configuration)) |
| `FULLREPO_RUNNERS_NATIVE_ENABLED` | `false` | Native sessions; off: `create_workspace` on a device answers `native_disabled` |

## Set up

```sh
cd ~/code/my-app                 # a FullRepo checkout (or pass --server and --repository)
fr agent setup                   # sign in in the browser; registers this device for this repository
fr agent share                   # share this directory: files only
fr agent share --allow-exec      # ... or also native shell commands
fr agent share --allow-pty       # ... or also interactive terminals (implies --allow-exec)
fr agent share --allow-exec --allow-browser   # ... and a browser for local web apps (S4, see Browser)
fr agent start                   # runs in the background, reconnects by itself
fr agent status
```

| Command | Effect |
| --- | --- |
| `fr agent setup [--server URL] [--name NAME] [--repository KEY]...` | Signs you in through the browser (device flow of your identity provider) and registers this device for the named repositories. On a registered device: adds repositories (signed in again). `FULLREPO_ENROLL_TOKEN` uses a token created with `POST /api/runners/enrollments` instead |
| `fr agent share [DIR] [--name N] [--repository KEY] [--read-only] [--allow-exec] [--allow-pty] [--allow-browser] [--browser-origin URL]...` | Shares a directory under a name. Default repository: the checkout's own. Refuses `/`, your home directory and the agent's own directory |
| `fr agent browser install` / `status` | Installs Playwright and its Chromium for the agent / shows whether Node.js, Playwright and Chromium are ready ([Browser](#browser)) |
| `fr agent unshare NAME\|DIR` | Stops sharing; its sessions end within about 10 seconds |
| `fr agent start` / `run` / `stop` | Background, foreground (for service managers), stop. Stopping interrupts running commands; they are never started again |
| `fr agent status [--json]` | Device, server, process, shared projects, sessions, running commands |
| `fr agent end-sessions` | Ends every session on this device now and stops what runs in them |
| `fr agent autostart on\|off` | Start on login: a LaunchAgent (macOS) or a user systemd unit (Linux) |

The agent keeps its state in `~/.fullrepo-agent` (`FULLREPO_AGENT_HOME`), mode 0700: its Ed25519 key (`identity.key`,
0600; only the public key ever leaves the machine), `config.json` (server, device ID, shared projects), `sessions.json`,
`agent.log` and `runs/` (output of commands, below). A device belongs to one FullRepo user: nobody else can use it,
administrators included. Revoke it with `DELETE /api/runners/{id}` (or later the management UI); the agent then ends its
sessions and exits, the files stay.

## What AI clients do

Discovery and sessions use the workspace tools ([MCP.md](MCP.md)):

1. `list_runners`: your devices have `kind: "native"` and `projects`, each with `write`, `exec`, `pty`.
2. `create_workspace` with `runnerId` and `project` opens a **session** on that directory (default 8 hours, up to 7
   days). Its changes are compared with the commit the checkout is on (if the server has it), otherwise with `ref` or
   the default branch.
3. Files: `read_workspace_file`, `list_workspace_files`, `search_workspace`, `edit_workspace_file` (targeted edits with
   `expectedHash`), `write_workspace_file`, `delete_workspace_file`, `read_workspace_file_range` (any size, in parts),
   `get_workspace_changes`, `commit_workspace` (through every repository rule and commit protection, as any commit).
   Several files in one call: `read_workspace_files` (up to 20, also byte ranges) and `apply_workspace_changes` (up to
   50 creates, writes, edits, patches, deletes and moves, checked together; see
   [RUNNERS.md](RUNNERS.md#bulk-file-operations-o2o3)). Moving a file needs an agent from this release (capability
   `fs.move`: one rename that never replaces a file); everything else works with older agents.
4. Commands: `start_execution` (`workingDirectory`, `env`, `timeoutSeconds` up to 86400, `pty`), `get_execution`
   (`waitSeconds`), `get_execution_logs` (cursor `after`/`nextAfter`), `read_execution_output` (full output on the
   device, by byte range), `send_execution_input` (text, `interrupt`, `eof`, `terminate`, `kill`), `cancel_execution`.
   One command at a time per session; open another session for parallel work (up to 16 per user). Several commands in
   a row: `run_batch` (O1, up to 20 steps, one call; see [RUNNERS.md](RUNNERS.md#batches-o1)); a short command answers
   in one call with `start_execution` `waitSeconds`. Batch steps are ordinary commands to the agent: no agent update
   is needed.
5. `destroy_workspace` ends the session; the files stay.

### Large data stays on the machine

Process it where it is: a command such as `curl -s http://127.0.0.1:8080/report | jq '.items | length'` or a Python
script transfers only its answer. A response saved to a file is read with `read_workspace_file_range` (at most 128 KiB
per MCP call, 1 MiB per REST call), with `wholeHash` to check that later parts come from the same version. Output of a
command is kept on the device up to 256 MiB per stream (beyond that it is counted, not kept, `dropped`) for 24 hours
and 2 GiB for all commands together; the server stores at most `maxOutputBytes` (1 MiB) of it as log, with
`logTruncated` and `outputOnDevice` (`stdoutBytes`, `stderrBytes`, `dropped`).

## Browser

Status: S4 (0.3.0), **experimental**. AI clients can open the web application of a shared project in a browser on the
device, look at it and use it: screenshots they can see (desktop, tablet and mobile sizes), the accessibility tree,
text, HTML and layout of the page, clicks and typing, console messages and network requests. After they change the code,
they reload and look again. The browser comes from Playwright, driven by the agent: Chromium by default, Firefox and
WebKit on request. There is no browser engine of FullRepo's own, and no installed desktop browser (Google Chrome,
Safari, Firefox) is needed or used.

```sh
fr agent browser install                     # once: Playwright 1.66.0 + Chromium (needs Node.js 18+ and npm)
fr agent browser install --engine webkit     # optional engines, when wanted: firefox, webkit
fr agent browser status                      # Node.js, Playwright and each engine
fr agent share --allow-exec --allow-browser  # per project; --allow-exec to let the AI start the dev server
fr agent restart
```

| What | How |
| --- | --- |
| Off by default | Per project: `--allow-browser`. The server refuses browser tools for other projects (`not_authorized`), and the device refuses them too |
| Where pages may go | Loopback only: `localhost`, `*.localhost`, `127.x.x.x`, `[::1]`. More origins only if you list them: `--browser-origin https://staging.example.com` (repeat; `*` allows any). This holds for **every** request of the browser: navigations, redirects, images, scripts, frames, fetches and WebSockets. The driver checks each request, and the browser has to send everything that is not loopback through a small proxy inside the driver that lets through only listed origins, so a redirect hop cannot slip past either. Refused requests are logged as `blocked` in the console. A page that loads fonts or scripts from a CDN needs that origin listed |
| Engines | `chromium` (default), `firefox`, `webkit`, chosen with `engine` on `browser_navigate`; the choice stays for the session's browser. Firefox and WebKit are optional (`fr agent browser install --engine ...`); an engine that is not installed answers `browser_not_installed`, one that cannot start on the machine `browser_unavailable`. Firefox has no mobile emulation in Playwright: `mobile` and `tablet` give it the size, touch and user agent only. See [limitations](#browser-engine-limitations) |
| Its own profile | One profile per project and engine in `~/.fullrepo-agent/browser/profiles/<project>/<engine>`, never your own browser or its cookies. Logins into your app persist there between sessions; delete the directory to forget them. One session per project can have the browser open at a time (`browser_busy` otherwise) |
| Headless | Invisible by default. `FULLREPO_AGENT_BROWSER_HEADED=1` in the agent's environment shows the window |
| Data stays on the device | Full screenshots: `~/.fullrepo-agent/browser/shots/<session>/` (0600), deleted after 24 hours or beyond 512 MiB. The AI receives a bounded copy (PNG, or JPEG when the PNG is too large; at most about 170 KB with the default 256 KiB MCP response limit), console and network lists in pages, response bodies only on request and at most 128 KiB |
| Secrets | Header values whose names look like credentials (`Authorization`, `Cookie`, `*token*`, `*key*`...) and such query values are replaced before they leave the device; the server applies its credential redaction to all text as well. What is typed into pages is audited by size only |
| Lifetime | The browser starts on the first browser tool call of a session and closes when the session ends (also `fr agent end-sessions`, `unshare`, expiry), after 30 idle minutes, with `browser_close`, or when the agent stops. An operation has about 23 seconds; a browser that does not answer is closed and opens again on the next call |
| Audit | `browser.operate` for navigation, interaction and closing (URL, action, size of typed text) |

Requirements: Node.js 18 or later (`node` on `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, or `FULLREPO_AGENT_NODE`).
On Linux, Chromium needs system libraries; `fr agent browser install` prints the command to add them. The browser runs
as your OS account like commands do; it is no sandbox either.

What AI clients use ([MCP.md](MCP.md)): `browser_navigate` (URL, `reload`, `back`, `forward`, `viewport`, `engine`,
optional screenshot), `browser_screenshot`, `browser_inspect` (`aria`, `text`, `html`, `layout`), `browser_interact` (click,
fill, type, press, select, check, scroll, wait...), `browser_console`, `browser_network`, `browser_close`,
`browser_request_handoff`, `browser_handoff_status`. Screenshot results are a text block and an image block only, the
shape ChatGPT showed to the model in the S4.0 test.

### Browser handoff

When a page needs a person (signing in, MFA, a CAPTCHA), the AI does not ask for credentials: it calls
`browser_request_handoff`. On the device, the session's browser opens **in a visible window** with the project's own
profile, at the page the AI was on (or `url`), and a second tab shows what the AI asked and two buttons: **Resume AI**
and **Cancel**. The person signs in there. Resume AI closes the window and the AI goes on in its headless browser,
signed in: cookies (also those of the session only), `localStorage` and `sessionStorage` of the page the person ended
on are carried over inside the driver, and the page opens again without one-time sign-in parameters (`code`,
`state`, tokens). Details, security properties and the acceptance run: [BROWSER-HANDOFF.md](BROWSER-HANDOFF.md).

| What | How |
| --- | --- |
| Who may ask | Whoever may use the session's browser: the session's owner, `push` access, a project shared `--allow-browser`. A read-only project with only a browser is enough |
| The AI meanwhile | Every browser tool but `browser_handoff_status` and `browser_close` answers `handoff_active`: no screenshots, page text, console or network. Nothing the person does is recorded; afterwards one console note lists the origins that were blocked, origins only |
| The AI asks | `browser_handoff_status` (`wait` up to 20 s): `waiting`, `resuming`, `resumed` (with the page it now has), `cancelled`, `timed_out`, `failed`. Never URLs, titles or text of the person's window |
| Allowed origins | The same boundary as for the AI: a sign-in on another origin (`auth.example.com`) has to be listed with `--browser-origin` |
| Resume and Cancel | Only in the window: the control tab is served on `http://fullrepo-handoff.localhost/<random token>` and only to that tab, so no page and no request of the AI can press them. A closed control tab comes back |
| Cancel, timeout, closed window | The window closes; the AI gets its browser back as it was before the request, nothing of the person's window. Default timeout 10 minutes (`timeoutSeconds`, 30 to 1800) |
| The AI withdraws | `browser_close` during a handoff closes the person's window (`cancelled`) |
| Session ends, agent stops | The window closes with the browser, as before |
| Needs | A desktop session on the device. macOS: the agent runs in your login session (`fr agent autostart`). Linux: `DISPLAY` or `WAYLAND_DISPLAY`; a user service started without them uses `:0` / `wayland-0` when they exist. Windows: the agent in WSL with WSLg. No display: `handoff_unavailable` |
| Audit | `browser.operate` with `op: handoff` (requested URL, reason, origin, expiry) |
| Versions | Server and agent 0.8.0. An older agent answers `runner_unsupported` (update with `fr self-update`); nothing is sent to it |

### Browser engine limitations

| Platform | Chromium | WebKit | Firefox |
| --- | --- | --- | --- |
| macOS 27 (Apple silicon), tested | works | works | **does not start**: Playwright 1.66's Firefox build exits with "Could not find profile folder" on this macOS version (also outside FullRepo); answered as `browser_unavailable` |
| Linux x86_64 (Ubuntu 24.04, Playwright's image), tested | works | works | works |
| Linux, other distributions | needs system libraries: `playwright install-deps chromium` as administrator (the install command prints it) | the same, `install-deps webkit` (several more libraries) | the same, `install-deps firefox` |
| Windows | no native agent: the agent runs in WSL (Linux row); a browser handoff window needs WSLg | | |

WebKit is Playwright's WebKit build, close to Safari but not Safari itself; Chromium is "Chrome for Testing", not
your Google Chrome.

## Sessions, disconnections and restarts

| Situation | What happens |
| --- | --- |
| The network drops, the MCP call times out | Nothing stops on the device. The agent reconnects (1 s up to 60 s backoff); the AI client asks `get_execution` again |
| The agent crashes or restarts | Commands run under a detached supervisor process and go on; the new agent process follows them and reports their output and result: `recovered: true` |
| The agent is away longer than the lease (60 s) | The server marks the command `lost`; when the device reports it again while the session is open and within the command's time limit, it is taken back (`running`, then its result) with `recovered: true` |
| `fr agent stop` | Running commands are killed and reported `interrupted` at the next start |
| Reboot or shutdown of the machine | No supervisor and no recorded exit: `lost` |
| Terminal (`pty`) and an agent restart | A terminal belongs to the agent process: `interrupted` |
| `fr agent end-sessions`, `unshare`, session expiry | The session's command is killed: `cancelled`; its browser closes |
| The same `idempotencyKey` again | The first execution is returned; nothing starts twice. A delivered job is recorded on disk before it runs, so a repeated delivery is refused |

**No interrupted, lost or cancelled command is ever run again automatically.** Check the files before running it
again yourself. Sessions (which project, until when) survive agent restarts; they end with their expiry, on request or
when the device is revoked. An AI client that disconnects does not go on reasoning: the commands it started go on,
and the client (or another one) picks them up with `get_workspace` and `get_execution`.

## Limitations

- Windows: not implemented.
- No enforced OS restriction for commands (see above); sandbox runners are the isolated alternative.
- A terminal does not survive an agent restart.
- Output sent between a crash of the agent and its delivery can be missing from the server's log; the full output is
  still on the device (`read_execution_output`).
- The session's view of changes compares the directory with a commit; uncommitted local work of other tools shows up as
  changes too.
