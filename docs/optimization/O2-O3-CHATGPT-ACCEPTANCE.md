# O2/O3 — ChatGPT acceptance (bulk workspace files)

Status: **prepared, not executed.** Run it in a real ChatGPT conversation against production 0.7.0, using a new
private throwaway repository with the fixture in
[deploy/o2o3-acceptance/chatgpt-project/](../../deploy/o2o3-acceptance/chatgpt-project/). It needs no secret
or production data. It takes about 15 minutes.

Use `<repo>` = `o2o3-chatgpt-<yyyymmdd>` throughout.

## 1. Setup

1. **Check the server.** `curl -s https://fullrepo.iso.com.az/api/version` should show `"version":"0.7.0"`.
2. **Create the repository.** In the web UI: **Repositories** → **New repository** → `<repo>`, **Private**.
3. **Push the fixture:**
   ```sh
   mkdir ~/<repo> && cd ~/<repo>
   cp -Rp <FullRepo checkout>/deploy/o2o3-acceptance/chatgpt-project/. .
   fr init && fr remote-config --url https://fullrepo.iso.com.az --repo <repo>
   fr save -m "O2/O3 acceptance fixture" && fr push
   ```
4. **Share the directory with your current agent. Do not update it yet.** Scenario E needs the old one first.
   ```sh
   fr agent status            # note the repositories this device already serves
   fr agent setup --repository <existing-1> … --repository <repo>   # repeat every existing one
   fr agent share --repository <repo>       # writable by default; no --allow-exec needed
   fr agent start && fr agent status
   ```
5. **Refresh the ChatGPT connector:**
   - Go to **Settings → Apps & Connectors → FullRepo → Refresh** (or **Update actions**).
   - Check that `read_workspace_files` and `apply_workspace_changes` are listed and enabled.
   - Only if they are missing: disconnect and reconnect the connector with the same URL
     (`https://fullrepo.iso.com.az/mcp`).
   - Start a **new conversation** with the connector enabled.
6. **Open a session from ChatGPT.** Ask it to call `list_runners` and then `create_workspace` with
   `{"repo":"<repo>","runnerId":"<your device>","project":"<repo>"}`. Record `<workspaceId>`.

## 2. Scenarios

For each scenario, record the MCP calls, the approval prompts ChatGPT shows, and the time from sending the prompt to
the final answer.

| # | Prompt to ChatGPT (paraphrase is fine) | Expected |
| --- | --- | --- |
| A | "With one `read_workspace_files` call, read `notes/n01.txt` … `notes/n10.txt` and `notes/missing.txt`." | 1 call, no approval (read-only). 10 items `ok` with hash and size; `missing.txt` is `error: file_not_found`, and the other files are still returned |
| B | "With `apply_workspace_changes` and `dryRun: true`, plan these: create `out/summary.txt` (`ten notes reviewed`); edit `notes/n01.txt` `status: draft` → `status: done`; patch `config.json` so that `"debug": false` becomes `"debug": true`; delete `notes/n10.txt` using its hash from A." | 1 call, 1 approval. `status: validated`, 4 operations `valid` with `plannedHash`. Nothing changes on disk: `git`-free check with `ls ~/<repo>/out` → no such directory |
| C | "Now apply exactly the same operations for real with `idempotencyKey` `o2o3-c1`." Then: "Send the identical call again." | First call: 1 approval, `status: applied`, summary `created 1, modified 2, deleted 1`, a `requestId`, and per-file `previousHash`/`hash`. Repeat: `replayed: true`, the same answer, files unchanged (check `cat ~/<repo>/notes/n01.txt`) |
| D | "Write `notes/n02.txt` with new content, using the hash of `notes/n01.txt` from A as `expectedHash`, and in the same call create `out/d.txt`." | `status: refused`. The write is `refused` with `conflict` and `currentHash`; the create is `valid` but **not** created (`ls ~/<repo>/out/d.txt` → absent) |
| E1 | (Agent still 0.3.0) "Move `scripts/run.sh` to `bin/run.sh` with its current hash." | Error `runner_unsupported`, telling you to update the agent; nothing changed (`ls -l ~/<repo>/scripts/run.sh` still there) |
| E2 | **You** update the device: `fr self-update`. This restarts the agent; check with `fr --version` → `fr 0.7.0` and `fr agent status` → connected. Then repeat the E1 prompt in the same chat (if ChatGPT reuses the old session, ask it to `get_workspace` first). | `status: applied`, `moved 1`. `ls -l ~/<repo>/bin/run.sh` keeps `-rwxr-xr-x`, and `sh ~/<repo>/bin/run.sh` prints `run.sh: ok` |
| F | "Dry-run a write of `notes/n03.txt` with content `from chatgpt` using its current hash." Wait for `validated`. **Then you** edit `~/<repo>/notes/n03.txt` in an editor and save. Then: "Apply that write now (no dry run)." | `status: refused` with `conflict`; your edit is still in the file |
| G | "In one call: write `notes/n04.txt` (`four`), write `notes/n05.txt` (`five`), both with current hashes." | 1 approval, `applied`. Compare with doing the same with two `edit_workspace_file` calls: 2 approvals |

**Pass criteria:**
- A–G behave as listed.
- No scenario changes a file that the answer reports as not applied.
- Every write call needs at most one approval.

**Optional:** check the history on the repository's **AI activity** page. Each `apply_workspace_changes` call has an
`mcp.call` row (with `operations`, `durationMs`). `workspace.files.apply` events (request ID, paths, statuses, hashes)
are in the audit table; an admin can query them by workspace, e.g.
`SELECT details FROM fullrepo_audit_events WHERE action='workspace.files.apply' AND target='<workspaceId>'`.

## 3. Teardown

1. Ask ChatGPT to call `destroy_workspace` with `<workspaceId>`. This ends the session; the files stay on disk.
2. `fr agent unshare ~/<repo>`. Keep the agent running for your other repositories.
3. `rm -rf ~/<repo>`.
4. Delete `<repo>` in the web UI: **Settings → General → Delete this repository**.

## 4. Results

| # | MCP calls | Approvals | Time | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| A | | | | | |
| B | | | | | |
| C | | | | | |
| D | | | | | |
| E1 | | | | | |
| E2 | | | | | |
| F | | | | | |
| G | | | | | |
