# S3.1 acceptance with ChatGPT Plus (to be run by the owner)

Setting: production `https://fullrepo.iso.com.az` with runners and native sessions on, the native agent running on the
owner's Mac, and a disposable test repository `native-agent-test` whose checkout on the Mac is the only shared project.

## 1. Refresh the connector in ChatGPT

The connector itself does not change: URL `https://fullrepo.iso.com.az/mcp`, the same OAuth client.

1. ChatGPT → **Settings → Apps & Connectors** (on some accounts: **Connectors**) → **FullRepo**.
2. Use **Refresh** (or **Update actions**). If the tool list does not change, **disconnect** and **connect** again with the
   same URL, and sign in through `auth.iso.com.az` when asked.
3. Check the tool list: it now has **62** tools, including `list_runners`, `create_workspace`, `start_execution`,
   `get_execution`, `get_execution_logs`, `send_execution_input`, `read_execution_output`, `read_workspace_file_range`,
   `get_workspace_changes`, `commit_workspace` and `destroy_workspace`.
4. Start a **new conversation** with the FullRepo connector enabled. A conversation keeps the tool list it started with.

On the Mac, before starting: `fr agent status` shows `Agent : running` and the project `native-agent-test` with commands
`on`.

## 2. The prompt (paste as one message)

```text
Use the FullRepo connector for repository "native-agent-test". This is an acceptance test of the native agent on my Mac;
do every step with FullRepo tools, report each tool call's result briefly, and stop at the first failure.

1. list_runners: find my Mac (kind "native", status online) and its project "native-agent-test". Show its flags.
2. create_workspace on that runner with project "native-agent-test". Wait until it is ready (get_workspace).
3. list_workspace_files, then write_workspace_file "app/stats.py" with a Python script that reads a JSON file given as
   argument, whose top-level key "items" is a list of objects with a number "value", and prints count, sum and max.
   Then write "app/test_stats.py" with a unittest for it (use a temporary file).
4. start_execution "python3 -m unittest discover -s app -v", follow it with get_execution (waitSeconds 20) and show the
   exit code and the last output lines.
5. Make the test fail on purpose with edit_workspace_file (one targeted replacement, using the hash you read), run the
   tests again and show the failure, then revert the edit the same way and show them passing.
6. Large data on the device: start_execution with a command that creates "data/big.json" of about 50 MB
   (400000 items with a "value" field) using python3, then run "python3 app/stats.py data/big.json". Do not read the
   50 MB file whole: report only the script's answer and then read the first 2000 bytes of data/big.json with
   read_workspace_file_range (with wholeHash) and show size and sha256.
7. A long command: start_execution "for i in $(seq 1 30); do echo tick $i; sleep 2; done" with timeoutSeconds 300.
   Read its output twice with get_execution_logs using the cursor (after/nextAfter) while it runs, then cancel_execution
   and show the final status.
8. A terminal: start_execution with pty true and the command
   "printf 'name? '; read name; echo hello $name; sleep 120". When "name?" appears, send_execution_input "ChatGPT\n",
   show the greeting, then send_execution_input signal "interrupt" and show the final status.
9. get_workspace_changes with diff true. Then create_branch "native-acceptance" from the default branch and
   commit_workspace to it with message "S3.1 native acceptance" and only the paths "app".
10. destroy_workspace, and confirm that the files stay on my Mac (they are not deleted).

At the end give a table: step, tools used, result (passed/failed), and anything unexpected.
```

## 3. Checks by the owner on the Mac (during or after)

| Check | How |
| --- | --- |
| Files really changed on disk | `ls ~/FullRepoNativeTest/native-agent-test/app` shows `stats.py` and `test_stats.py`; `data/big.json` is about 50 MB |
| Nothing outside the project | The work happened in `~/FullRepoNativeTest/native-agent-test` only |
| Local termination | During step 7 or 8 (optional): `fr agent end-sessions`. ChatGPT then sees `cancelled` and the session ends |
| Commit | The web UI shows branch `native-acceptance` with the commit from step 9 |
| Afterwards | `fr agent stop` (or leave it running). To remove everything: see the rollback in [the deployment plan](AI-CODING-S3.1-DEPLOYMENT-PLAN.md#rollback) |

Record per step: pass/fail, timing, and any client-side refusal, confirmation dialog or timeout. ChatGPT may ask for a
confirmation before write tools; that is expected.
