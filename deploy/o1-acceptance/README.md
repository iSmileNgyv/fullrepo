# O1 local acceptance

`run.sh` runs the server built from this branch, the released agent `fr` 0.3.0 and a fake identity provider
(`cli/e2e/fake_idp.py`) on this machine only, with a throwaway database in the `fullrepo-test-pg` container
(port 55432), and checks batches, bounded waiting, cancellation, idempotency, restarts, agent stop/start,
the execution rate limit and credential revocation/lifetime over MCP.

```
cd cli && CARGO_INCREMENTAL=0 cargo build --release -p fullrepo-server     # then, from the repo root:
FR=~/.local/bin/fr SKIP_BUILD=1 deploy/o1-acceptance/run.sh               # about 4 minutes (includes a 65 s rate-window wait)
KEEP=1 ...                                                                # keep the scratch directory
```

- `FR` must be the agent 0.3.0 (`fr --version`). HOME, agent state, blobs and projects are in one temporary directory;
  the real `~/.fullrepo*` is not used. The database `fullrepo_o1_acc_*` is dropped at the end.
- Needs Docker (`fullrepo-test-pg` running), `jq`, `python3`, `curl`, `openssl`. Check `df -h /` first.
- Not covered: sandbox batches (need the S3 sandbox images), Bearer-JWT `exp` and web-session expiry (integration tests).
