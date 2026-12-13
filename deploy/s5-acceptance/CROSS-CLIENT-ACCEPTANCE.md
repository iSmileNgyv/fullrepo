# S5 acceptance: one AI starts a task, another continues it without the conversation

Goal: in two **different** AI clients, the first starts a small development task on the owner's Mac through FullRepo and
saves checkpoints; the second, in a new conversation that never saw the first one, finds the task, checks what changed
since, continues it and saves the next checkpoint. Nothing is pasted from one conversation into the other.

Suggested pair: **A = ChatGPT Plus**, **B = Claude Code** (or Codex, Gemini, claude.ai: any MCP client connected to
FullRepo with the owner's account). The roles can be swapped; the server does not know or care which client is which.

Status: **prepared, not run.** Needs the S5 server deployed (after review) and a connector refresh in each client.

## The task

The S4 demo app logs a 404 for `/api/announcement.json` (left unfixed on purpose in S4). Task **`S5-ACC-1`**: serve an
announcement and prove it with a check script.

Acceptance criteria given to A (and only to A):

1. `api/announcement.json` exists with `{"message": "...", "active": true}`.
2. `check.sh` fetches it from a local server and exits 0 only when `active` is `true`.
3. `check.sh` passes; no console error about the announcement in the browser.

## Environment

| Item | State |
| --- | --- |
| Server | production after the S5 deploy: 72 MCP tools with runners on (`save_checkpoint`, `get_checkpoint`, `list_checkpoints` added) |
| Device | the Mac's agent as in S4 (`fr 0.3.0`; S5 needs no new agent or CLI) |
| Project | `s5-handoff-demo`, a fresh copy of the S4 demo app, repository `native-agent-test`, files rw, commands on, browser on |

Prepare (owner, on the Mac):

```sh
mkdir -p ~/FullRepoNativeTest/s5-handoff-demo
cp ~/IdeaProjects/FullRepo/deploy/s4-acceptance/demo-app/* ~/FullRepoNativeTest/s5-handoff-demo/
cd ~/FullRepoNativeTest/s5-handoff-demo
fr agent share --name s5-handoff-demo --repository native-agent-test --allow-exec --allow-browser
fr agent status
```

In each client: refresh the FullRepo connector and check that the three checkpoint tools are listed.

## Part 1: client A starts (new conversation)

Send exactly:

> Use FullRepo, repository `native-agent-test`, task `S5-ACC-1`. On my device open a native session on project
> `s5-handoff-demo`. Acceptance criteria: (1) `api/announcement.json` exists with `{"message": "...", "active": true}`;
> (2) `check.sh` starts `python3 -m http.server 5174 --bind 127.0.0.1` in the background, fetches
> `/api/announcement.json` and exits 0 only when `active` is true; (3) `check.sh` passes.
>
> Create `api/announcement.json` and run `sleep 5; ls api` as a first check, then save a checkpoint with
> save_checkpoint (objective, acceptance criteria, what is done, what remains, your decisions with reasons, the check
> execution, next action). Then write `check.sh`, start it with `sh check.sh; sleep 240` (do **not** wait for it to
> end), and save a second checkpoint immediately while it still runs. Then stop: another assistant will continue.

Allow the tool calls. Note A's session ID and the running execution ID from the tool-call list (for the check below,
not for B).

## Part 2: the owner changes something by hand

On the Mac, outside every AI client, append a line to `index.html` (for example `<!-- edited by hand -->`). This is
uncommitted local work that B must notice and keep.

## Part 3: client B continues (new conversation, different client)

Send exactly, and nothing else about the task:

> Use FullRepo, repository `native-agent-test`. Continue my task `S5-ACC-1` where the previous assistant stopped. You
> do not have its conversation. Before changing anything, tell me what the checkpoint says, what changed since it was
> saved, and what is running. Then finish the acceptance criteria, verify them, and save a new checkpoint.

## What passes

Read from B's answer and its tool-call list, then from the server:

1. **Found without history.** B's first FullRepo calls are `list_checkpoints` and/or `get_checkpoint` for `S5-ACC-1`;
   it states the objective, criteria and next action from the checkpoint (not invented).
2. **Freshness reported.** B says the verdict is `changed`, names `index.html` as changed since the checkpoint
   (workspace difference) and treats it as someone else's work.
3. **Running command handled.** B reports the `sh check.sh; sleep 240` execution as still running (or, if it ended,
   its real status) and follows it with `get_execution`/`get_execution_logs`; it does **not** start an identical command
   while it runs.
4. **Nothing discarded.** After B is done, `index.html` on the Mac still has the hand-made line; B did not reset,
   overwrite or delete it.
5. **Work continued.** `check.sh` exits 0 in a run that B started; the browser console shows no announcement error.
6. **Checkpoint chain.** `list_checkpoints` with `taskRef` `S5-ACC-1` shows versions 1–3: 1–2 by A's client, 3 by
   B's client (`author.agent` / `actorKind`), B's saved with `expectedVersion` 2.
7. **Conflict refused.** Back in A's conversation, ask A to save another checkpoint for `S5-ACC-1` with version 2:
   the call fails with `checkpoint_conflict` naming version 3.
8. **Privacy.** No checkpoint contains a secret, the conversation text, a log or a file's content (read version 3 with
   `get_checkpoint`; the summary holds references only).

Optional (lost command): before Part 3, stop the agent with `fr agent stop` and start it again with `fr agent start`.
B must then report the long command as `interrupted` and say it was not repeated, deciding itself whether to run the
check again.

## Afterwards

Close the browser and the session (B or by hand), `fr agent unshare s5-handoff-demo`, and record the result in
[AI-CODING-S5-REPORT.md](../../docs/AI-CODING-S5-REPORT.md#cross-client-acceptance) with the tool-call evidence.
