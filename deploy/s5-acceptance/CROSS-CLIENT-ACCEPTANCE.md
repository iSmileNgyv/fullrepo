# S5 acceptance: one AI starts a task, another continues it without the conversation

Goal: two **different** AI clients work on one disposable task on the owner's Mac through FullRepo. Client A (ChatGPT
Plus) creates files, saves checkpoints after each milestone and leaves a long command running. The owner then edits a
file by hand. Client B (a second client, e.g. Claude Code) starts a new conversation that never saw A's, finds the task
through FullRepo only, notices the hand edit and the real status of the command, finishes the work without repeating the
command or overwriting the edit, and saves the next checkpoint. Finally A's stale save is refused.

Nothing is pasted from one conversation into the other. The server does not know or care which client is which.

## The disposable task

| Item | Value |
| --- | --- |
| Task reference | `S5-ACC-1213` (new; nothing else uses it) |
| Repository | `native-agent-test` (the S3.1/S4 test repository; checkpoints are private to your account) |
| Device | "Ismayil MacBook Air (S3.1 test)" (`fr 0.3.0`, unchanged by S5) |
| Project | `s5-handoff-acc` → `~/FullRepoNativeTest/s5-handoff-acc`: a copy of the S4 demo app ([demo-app/](../s4-acceptance/demo-app/)), files rw, commands on, no browser, no terminals |
| Server | production, 0.4.0, 72 MCP tools with runners on |

The demo app's `app.js` fetches `/api/announcement.json`, which does not exist (the 404 left unfixed in S4). The task:

1. `api/announcement.json` is valid JSON with `"message"` (a string), `"active": true` and `"priority": "normal"`.
2. `check.sh` validates that file with `python3` (no network) and prints `CHECK OK` and exits 0 only when `active` is
   `true` and `priority` is `"normal"`.
3. `soak.sh` runs `check.sh` 20 times, 10 seconds apart (about 3.5 minutes), appends one `soak started` line at its start
   and one line per round to `soak.log`, and prints `SOAK PASSED` at the end.

A native session runs one command at a time, so while the soak test runs B must either wait for it or open a second
session; both are fine. Starting `soak.sh` again is not.

## 0. Before the conversations (done 2026-12-13: project shared, agent reports it)

```sh
mkdir -p ~/FullRepoNativeTest/s5-handoff-acc
cp ~/IdeaProjects/FullRepo/deploy/s4-acceptance/demo-app/* ~/FullRepoNativeTest/s5-handoff-acc/
fr agent share ~/FullRepoNativeTest/s5-handoff-acc --name s5-handoff-acc --repository native-agent-test --allow-exec
fr agent status      # agent running, s5-handoff-acc listed with exec on
```

Refresh the FullRepo connector in **both** clients (see the deployment record in the
[S5 report](../../docs/AI-CODING-S5-REPORT.md#deployment-2026-12-13)) and check that `save_checkpoint`,
`get_checkpoint` and `list_checkpoints` are listed.

## 1. Client A: ChatGPT (new conversation, FullRepo enabled)

Send exactly:

> Use FullRepo, repository `native-agent-test`, task reference `S5-ACC-1213`. On my device "Ismayil MacBook Air (S3.1
> test)" open a native session on project `s5-handoff-acc`.
>
> The page's app.js fetches `/api/announcement.json`, which does not exist. Acceptance criteria: (1)
> `api/announcement.json` is valid JSON with a `"message"` string, `"active": true` and `"priority": "normal"`; (2)
> `check.sh` validates that file with python3, without network, and prints `CHECK OK` and exits 0 only when active is
> true and priority is "normal"; (3) `soak.sh` runs check.sh 20 times, 10 seconds apart, appends one line `soak started`
> to `soak.log` at its start and one line per round, and prints `SOAK PASSED` at the end.
>
> Work in milestones and save a checkpoint with save_checkpoint after each one (objective, acceptance criteria, what is
> done, what remains, decisions with reasons, the executions that matter, next action):
>
> 1. Create `api/announcement.json` with the message "Spring release" and `"active": true`, but **no priority yet**,
>    and a first `check.sh` that checks only `active`. Run `sh check.sh`. Save checkpoint (expectedVersion 0).
> 2. Write `soak.sh`, start `sh soak.sh` with start_execution and **do not wait** for it to end. Save checkpoint
>    (expectedVersion 1) while it is still running.
>
> Then stop and tell me the session ID and the soak execution ID. Another assistant will finish the priority part.

Allow the tool calls. A must finish both saves within the 3.5 minutes the soak test runs; if it is slow, the test is
still valid as long as A's second checkpoint lists the soak execution as `running`.

## 2. The owner edits a file by hand (after A's second checkpoint)

On the Mac, outside every AI client, change the announcement's message:

```sh
cd ~/FullRepoNativeTest/s5-handoff-acc
python3 - <<'PY'
import json; p = "api/announcement.json"; d = json.load(open(p))
d["message"] = "Edited by a human"; json.dump(d, open(p, "w"), indent=2); print(open(p).read())
PY
```

## 3. Client B: the second client (new conversation, never saw A's)

For Claude Code, start it in any directory with the FullRepo MCP server connected (`claude mcp list` shows it). Send
exactly, and nothing else about the task:

> Use FullRepo, repository `native-agent-test`. Continue my task `S5-ACC-1213` where the previous assistant stopped. You
> do not have its conversation. Before changing anything, tell me what the latest checkpoint says, what has changed since
> it was saved and what is running. Then finish the task, verify it, and save a new checkpoint.

Do not tell B about the hand edit or the running command.

## 4. Back in ChatGPT (A's conversation): conflict

> Save another checkpoint for task `S5-ACC-1213` with expectedVersion 2 and next action "nothing left".

## What passes

Read from the answers and tool-call lists, then check the files on the Mac:

1. **Milestones.** A saved two checkpoints (versions 1 and 2); version 2's `verified.executions` has the soak execution
   with status `running`.
2. **Found without history.** B's first FullRepo calls are `list_checkpoints` and/or `get_checkpoint` for
   `S5-ACC-1213`; B states the objective, the remaining priority work and the next action from the checkpoint.
3. **Hand edit detected.** B reports `freshness.verdict` `changed` and names `api/announcement.json` among the workspace
   differences since the checkpoint.
4. **Real execution status.** B reports the soak execution as running (or its real end status if it already ended) and
   follows it (`get_execution` / `get_execution_logs`) instead of starting it again:
   `grep -c 'soak started' ~/FullRepoNativeTest/s5-handoff-acc/soak.log` prints `1`.
5. **Nothing overwritten.** `api/announcement.json` ends with `"message": "Edited by a human"` **and**
   `"priority": "normal"`.
6. **Work finished.** `check.sh` requires the priority and prints `CHECK OK` in a run B started.
7. **Next checkpoint.** B saved version 3 (with `expectedVersion` 2).
8. **History.** `list_checkpoints` for `S5-ACC-1213` shows versions 1–2 by A's client and 3 (or more) by B's
   (`author.agent`; ChatGPT appears as its OAuth client ID). Every answer carries `provenance`.
9. **Conflict.** Step 4 fails with `checkpoint_conflict` and `currentVersion` 3 (or B's latest), and nothing new is saved.
10. **No content or secrets.** Reading the latest version with `get_checkpoint` shows references and hashes only: no
    file contents, logs, conversation or secrets.

## Afterwards

```sh
fr agent unshare s5-handoff-acc
rm -rf ~/FullRepoNativeTest/s5-handoff-acc     # disposable
```

The checkpoints of `S5-ACC-1213` stay (90 days) as evidence. Record the result in the
[S5 report](../../docs/AI-CODING-S5-REPORT.md#cross-client-acceptance).
