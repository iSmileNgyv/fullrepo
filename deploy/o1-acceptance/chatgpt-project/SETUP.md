# O1 ChatGPT Acceptance — Throwaway Setup & Teardown

Procedure to run the O1 ChatGPT acceptance scenarios (`docs/optimization/O1-CHATGPT-ACCEPTANCE.md`) in a new private throwaway repository on the production server (the only one the ChatGPT connector reaches) using this disposable shell-only fixture and native agent `fr` 0.3.0.

> Do **not** use production repositories, real secrets, or real credentials.

---

## Prerequisites

The ChatGPT connector reaches only the production server, so the test runs there in a **new private throwaway
repository** that holds nothing but this fixture and is deleted afterwards. No existing repository, real secret or real
credential is used.

1. Production `https://fullrepo.iso.com.az` at 0.6.0 or later (`GET /api/version`), which has `run_batch`, `get_batch`,
   `start_execution.waitSeconds` and `cancel_execution.batchId`.
2. Your account (owner) and the FullRepo connector already configured in ChatGPT.
3. Your Mac's existing native agent `fr 0.3.0` (`fr --version` prints `fr 0.3.0`). It stays registered; do not re-enroll it.

---

## 1. Create the throwaway repository

1. Web UI: **Repositories**, **New repository**, Name `o1-chatgpt-acceptance-<yyyymmdd>`, Visibility **Private**,
   **Create repository** (default branch `main`).
2. Copy the fixture outside this source tree and push it:
   ```sh
   mkdir ~/o1-chatgpt-acceptance-<yyyymmdd> && cd ~/o1-chatgpt-acceptance-<yyyymmdd>
   cp -R <FullRepo checkout>/deploy/o1-acceptance/chatgpt-project/{README.md,data.txt,scripts} .
   fr init
   fr remote-config --url https://fullrepo.iso.com.az --repo o1-chatgpt-acceptance-<yyyymmdd>
   fr save -m "O1 ChatGPT acceptance fixture"   # see `fr save --help`
   fr push
   ```

---

## 2. Start Native Agent 0.3.0 and Share the Project

> **Security note (`docs/NATIVE-AGENT.md`):** Native execution is **not a sandbox** (`restriction:none`). Commands run as your OS account with all its permissions. Share only this disposable directory.

From inside your disposable checkout directory (`~/o1-chatgpt-acceptance-<date>`):

```sh
cd ~/o1-chatgpt-acceptance-<date>

# Sign in via browser (IdP device flow) and register this device for the throwaway repo.
# On an already-registered device, this adds the repository after signing in again.
# (Alternatively, set FULLREPO_ENROLL_TOKEN from POST /api/runners/enrollments.)
fr agent status   # note the repositories this device already serves
# setup may replace the list: repeat --repository for EVERY existing repository plus the new one
fr agent setup --repository <existing-1> --repository <existing-2> --repository o1-chatgpt-acceptance-<date>

# Share this directory with native shell execution enabled
fr agent share --repository o1-chatgpt-acceptance-<date> --allow-exec

# Start the agent in the background and verify status
fr agent start
fr agent status
```

Confirm `fr agent status` (or `fr agent status --json`) shows:
- Agent running and connected to `https://fullrepo.iso.com.az`
- Shared project for `o1-chatgpt-acceptance-<date>` with commands (`exec`) enabled.

*(The native workspace/session itself is opened from ChatGPT in Step 4 via `list_runners` + `create_workspace`.)*

---

## 3. Connect / Refresh ChatGPT via the Existing MCP Connector

1. **Verify the server exposes the O1 tools** (optional curl check per `docs/MCP.md`):
   - `POST https://fullrepo.iso.com.az/mcp` with `tools/list` should list the tools (when runners, native, browser, and O1 are enabled), including `run_batch` and `get_batch`.
2. **Open the FullRepo connector in ChatGPT web:**
   - Go to **Settings → Apps & Connectors** (on some accounts: **Connectors**, or `https://chatgpt.com/plugins`) → **FullRepo**.
   - Ensure the connector points to the production endpoint `https://fullrepo.iso.com.az/mcp` with the Keycloak OAuth client (PKCE S256, `mcp:tools` scope).
3. **Refresh the tool list:**
   - Select **Refresh** (or **Update actions**).
   - Verify `run_batch` and `get_batch` appear alongside `list_runners`, `create_workspace`, `start_execution`, `get_execution`, `get_execution_logs`, `cancel_execution`, and `destroy_workspace`.
   - If a tool is listed but toggled off, enable it on the connection details page.
   - Only if new tools still do not appear: disconnect and reconnect with the same URL (sign in via SSO if prompted), or delete and re-add the connector.
4. **Start a new conversation** with the FullRepo connector enabled (cached tool lists belong to a conversation).

---

## 4. Run the Acceptance Scenario

Follow `docs/optimization/O1-CHATGPT-ACCEPTANCE.md` (§2 and §3) in the new ChatGPT conversation, using `<repo>` = `o1-chatgpt-acceptance-<date>`:

1. **Open the native workspace session:**
   - Ask ChatGPT to call `list_runners` with `{"repo": "o1-chatgpt-acceptance-<date>"}` and confirm your device appears as `kind: "native"`, `status: "online"`, with the shared project (`exec: true`).
   - Ask ChatGPT to call `create_workspace` with `{"repo": "o1-chatgpt-acceptance-<date>", "runnerId": "<runnerId>", "project": "<project>"}` and record `<workspaceId>`.
2. **Execute Scenarios (a) through (e)** using the prompts in `docs/optimization/O1-CHATGPT-ACCEPTANCE.md` §2:
   - **(a)** Fast read-only `start_execution` (`wc -l data.txt`, `waitSeconds: 10`) — completes inline in 1 MCP call (`exitCode: 0`, `5 data.txt`).
   - **(b)** `run_batch` of 10 short deterministic commands (`waitSeconds: 20`) — 1 `run_batch` call, 1 write approval, all 10 steps `completed` (`exitCode: 0`); save one `executionId` (e.g., step 4 `cat data.txt`) for (e).
   - **(c1)** Controlled failure stop-on-error (`continueOnError: false` with `sh scripts/fail.sh`) — batch `failed`, step 1 `completed` (`0`), step 2 `failed` (`3`), step 3 `skipped`.
   - **(c2)** Controlled failure continue-on-error (`continueOnError: true` on `sh scripts/fail.sh`) — batch `completed`, step 2 `failed` (`3`), step 3 `completed` (`0`, `must-run-after-fail`).
   - **(d)** Slow batch (`sh scripts/slow.sh`, `waitSeconds: 2`) → `cancel_execution` with `batchId` → `get_batch` (`waitSeconds: 5`) — batch `cancelled`, step 1 `cancelled`, step 2 `skipped`.
   - **(e)** `get_execution` + `get_execution_logs` (`stdout` and, if on `fail.sh`, `stderr`) for the saved `<executionId>` — confirm `batchId`, `batchStep`, and full output.
3. **Record real-session measurements** in `docs/optimization/O1-CHATGPT-ACCEPTANCE.md` §3:
   - Count MCP calls, visible ChatGPT approval prompts, and wall-clock client-side latency (stopwatch from prompt submit to final response).
   - Cross-check server `mcp.call` audit rows (`durationMs`) on the repository's **AI activity** page.

---

## 5. Teardown — Delete Workspace, Agent Share, and Repository

1. **End the workspace session in ChatGPT:**
   - Ask ChatGPT to call `destroy_workspace` with `{"repo": "o1-chatgpt-acceptance-<date>", "workspaceId": "<workspaceId>"}`. *(Ends the native session; local files stay on disk.)*
   - *(Optional local emergency stop: `fr agent end-sessions` cancels running commands and ends all sessions on the device.)*
2. **Unshare the project and stop the agent:**
   ```sh
   fr agent unshare ~/o1-chatgpt-acceptance-<date>
   fr agent stop
   ```
   Do **not** revoke the runner, turn autostart off or delete `~/.fullrepo-agent`: this is your real device, used
   by your other repositories. Optionally drop the throwaway repository from the device by running `fr agent setup` again with only the existing repositories.
3. **Delete the local throwaway checkout directory:**
   ```sh
   rm -rf ~/o1-chatgpt-acceptance-<date>
   ```
4. **Delete the throwaway repository** `o1-chatgpt-acceptance-<date>` on production:
   - Web UI: repository **Settings**, **General**, **Delete this repository** (owner; `DELETE /api/repositories/{key}`).
   - *(Note: finished executions, logs, batches, and ended workspaces are automatically purged after `FULLREPO_RUNNERS_RETENTION_DAYS`, default 30 days.)*
