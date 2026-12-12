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
fr agent start                   # runs in the background, reconnects by itself
fr agent status
```

| Command | Effect |
| --- | --- |
| `fr agent setup [--server URL] [--name NAME] [--repository KEY]...` | Signs you in through the browser (device flow of your identity provider) and registers this device for the named repositories. On a registered device: adds repositories (signed in again). `FULLREPO_ENROLL_TOKEN` uses a token created with `POST /api/runners/enrollments` instead |
| `fr agent share [DIR] [--name N] [--repository KEY] [--read-only] [--allow-exec] [--allow-pty]` | Shares a directory under a name. Default repository: the checkout's own. Refuses `/`, your home directory and the agent's own directory |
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
4. Commands: `start_execution` (`workingDirectory`, `env`, `timeoutSeconds` up to 86400, `pty`), `get_execution`
   (`waitSeconds`), `get_execution_logs` (cursor `after`/`nextAfter`), `read_execution_output` (full output on the
   device, by byte range), `send_execution_input` (text, `interrupt`, `eof`, `terminate`, `kill`), `cancel_execution`.
   One command at a time per session; open another session for parallel work (up to 16 per user).
5. `destroy_workspace` ends the session; the files stay.

### Large data stays on the machine

Process it where it is: a command such as `curl -s http://127.0.0.1:8080/report | jq '.items | length'` or a Python
script transfers only its answer. A response saved to a file is read with `read_workspace_file_range` (at most 128 KiB
per MCP call, 1 MiB per REST call), with `wholeHash` to check that later parts come from the same version. Output of a
command is kept on the device up to 256 MiB per stream (beyond that it is counted, not kept, `dropped`) for 24 hours
and 2 GiB for all commands together; the server stores at most `maxOutputBytes` (1 MiB) of it as log, with
`logTruncated` and `outputOnDevice` (`stdoutBytes`, `stderrBytes`, `dropped`).

## Sessions, disconnections and restarts

| Situation | What happens |
| --- | --- |
| The network drops, the MCP call times out | Nothing stops on the device. The agent reconnects (1 s up to 60 s backoff); the AI client asks `get_execution` again |
| The agent crashes or restarts | Commands run under a detached supervisor process and go on; the new agent process follows them and reports their output and result: `recovered: true` |
| The agent is away longer than the lease (60 s) | The server marks the command `lost`; when the device reports it again while the session is open and within the command's time limit, it is taken back (`running`, then its result) with `recovered: true` |
| `fr agent stop` | Running commands are killed and reported `interrupted` at the next start |
| Reboot or shutdown of the machine | No supervisor and no recorded exit: `lost` |
| Terminal (`pty`) and an agent restart | A terminal belongs to the agent process: `interrupted` |
| `fr agent end-sessions`, `unshare`, session expiry | The session's command is killed: `cancelled` |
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
