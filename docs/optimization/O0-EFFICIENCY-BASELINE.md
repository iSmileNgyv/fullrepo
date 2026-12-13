# O0 — Efficiency baseline

Date: 2026-12-13. Two sources, kept apart:

- **Measured (device):** `~/.fullrepo-agent/runs/*/{run,exit}.json` on the MacBook. These hold start and end times,
  exit codes and output sizes of every native command. Command text and output were **not** read, since they may
  contain credentials. Script: [o0-evidence/runs.py](o0-evidence/runs.py). Output:
  [o0-evidence/device-runs-2026-12-13.txt](o0-evidence/device-runs-2026-12-13.txt).
- **Measured (local benchmark):** a throwaway stack: the existing debug `fullrepo-server` 0.5.0, a private
  `postgres:16-alpine` container, the contract-test JWKS fixture as the issuer, and a separately enrolled `fr agent`
  0.3.0 with its own `FULLREPO_AGENT_HOME` sharing a scratch directory. All of it was removed afterwards. Script:
  [o0-evidence/bench.py](o0-evidence/bench.py). Output: [o0-evidence/result.json](o0-evidence/result.json).
- **Estimated:** anything derived from the above, marked *est.*

Nothing was built for this baseline: the debug server binary already existed. No production endpoint, credential or
database was touched. The user's own agent (pid 90634) and the two pre-existing containers were left untouched.

## 1. Environment

MacBook (Darwin 27). 228 GiB disk, 37 GiB free at start. Local benchmark: debug build, loopback only.

| Process | RSS | Notes |
| --- | --- | --- |
| `fullrepo-server` (debug) | 26 MB | after 160 MCP calls |
| `fr agent run` (bench instance) | 7 MB | idle after the run |
| PostgreSQL 16 container | 111 MiB | 3.3 % CPU in the snapshot |

Peak CPU was not sampled continuously; only the snapshot above exists. Disk use of the benchmark was below 50 MB.

## 2. The failed acceptance, from device records (measured)

Device session `wsp_…XX6QC5` (project `s5-handoff-acc`), 2026-12-13 19:09:39Z–19:37:21Z:

| Metric | Value |
| --- | --- |
| Commands (executions) | 21 |
| Session span | 1,662 s (27.7 min) |
| Sum of execution time | 171.6 s (**10.3 %** of the span) |
| Commands < 2 s | 19 of 21 |
| Longest commands | 135.9 s (ends 19:27:46Z; the debug server binary's mtime is 23:27 local, i.e. a `cargo build`), 27.1 s (*est.* Next.js build or tests) |
| Gap between consecutive short commands | median ≈ 9 s (6.0–11.7 s; 14 gaps) |
| Long gaps (> 90 s) | 6 gaps, 1,347 s total (**81 %** of the span): user interventions, approvals or model planning (*est.*; cannot be split further) |
| Non-zero exits | 1 (exit 2) |
| Output per command | 0.1–12.7 KB stdout; one build with 8.2 KB stderr |

Earlier sessions the same day had the same pattern, with two commands ending `timed_out` at 90 s and 45 s
(`wsp_…YPGHNB`, 15:58Z).

Resources left behind: `fullrepo-ui-audit-kc` (Keycloak, 127.0.0.1:18082) and `fullrepo-test-pg` (127.0.0.1:55432)
were still running when the audit started, so step 16 (cleanup) did not happen. They were not removed in this audit,
since they are not the audit's own. **The owner should remove them.** `fullrepo-test-pg` is also the integration-test
database the server tests expect (`tests/common/server.rs:36`), so it may be wanted.

**MCP calls (*est.*):**
- Lower bound: 21 × (`start_execution` + ≥ 1 `get_execution`) + `list_runners` + `create_workspace` + reads ≈ **45–60**.
- `start_execution` is a write tool, so ChatGPT asks to confirm each one unless the chat remembers approval. That
  gives **up to 21 confirmations** for this session.
- The real count is in the production MCP audit and was not read.

**Interpretation:**
- FullRepo time per command, about 0.4 s (§3), is small next to the client's about 9 s per turn.
- With ~45 calls × ~9 s ≈ 7 min of pure turn overhead, and up to 21 confirmations, *the number of turns* dominates.
  Execution speed and payload size matter much less.

## 3. Local benchmark (measured)

| Measurement | Result |
| --- | --- |
| `initialize` | 4,751 B response (instructions included); 448 ms first call (cold pool) |
| `tools/list` | **94,260 B**, 72 tools (47 read-only, 25 write); 48 ms |
| `ping` round trip | p50 6.1 ms, p90 11.5 ms, max 66.7 ms (n=50) |
| `list_repositories` round trip | p50 12.9 ms, p90 16.2 ms (n=30) |
| `commit_files`, 20 files | 836 ms, 30 KB request, 5.6 KB response |
| 5 repository files | `read_file` ×5: 5 calls, 141 ms, 15.8 KB · `read_files`: 1 call, 159 ms, 15.8 KB |
| Native session create | 313 ms (create + polls) |
| No-op command, start → result | **2 MCP calls**, wall p50 386 ms, p90 610 ms; agent-reported duration p50 70 ms (n=10) |
| 10 inspection commands, one by one | **20 calls**, 3,655 ms |
| Same 10 as one shell script | **2 calls**, 373 ms; `logTail` 860 chars, no per-step exit codes |
| 6 s command, poll every 0.5 s | 13 calls |
| 6 s command, `waitSeconds: 20` | 2 calls |
| Second start in the same session | `409 execution_running` |
| 300 KB stdout | `logTail` 4,000 chars; 2 `get_execution_logs` calls (limit 20) carried **613 KB** on the wire (text + `structuredContent`) |
| Idempotent repeat of `start_execution` | same execution id (no second run) |
| DB writes per MCP call | ≥ 2 (rate-window upsert + audit row); 141 audit rows for 160 calls |

**Derived (*est.*):**

| | Today | With batch + start-and-wait |
| --- | --- | --- |
| Calls for an N-command phase | 2N | 1–2 |
| Confirmations | N | 1 |
| Turn overhead at 9 s/turn, the 21-command session | ≈ 6.3 min | < 1 min |

## 4. Repeated context retrieval

- Repository reads already avoid repeats through `knownHash`, `check_freshness` and `get_changes_since`. Measured
  savings for these are in `benchmarks/mcp/results/2026-12-03/RESULTS.md` and `benchmarks/context/`.
- Workspace reads have no `knownHash`: every re-read returns the whole file.
- Each new MCP client session loads the 94 KB catalogue plus 4.7 KB of instructions, which is fixed overhead
  (roughly 25k tokens, *est.* at 4 bytes per token).

## 5. Failure recovery behaviour (measured or verified in code)

- Lost or interrupted commands are reported, never re-run (`fullrepo-runner/src/native.rs:733-783`).
- A repeat with the same idempotency key returns the first result (verified above).
- The agent reconnects by itself. The device log shows 113 failed connection attempts and 13 successful reconnects
  on 2026-12-13 (DNS outage 11:16–11:35Z, 502s during the deploy at 18:13Z). No execution in the session above was
  lost to them.

## 6. Not measured, and why

- Real ChatGPT MCP call count and latency: needs the production audit (forbidden by rule) or a client-side log.
  O1 adds `durationMs` to the audit so the next acceptance can be measured on the server.
- Browser operation latency: the bench share had no browser. S4 report numbers apply (`docs/AI-CODING-S4-REPORT.md`).
- Full UI journey time: the project has no real-API journey suite yet (audit §5).
