#!/usr/bin/env python3
"""Re-creates the incremental graph of a replayed repository's tip on the running benchmark stack (server.env) and prints a
structured diff against the stored from-scratch graph. Restarts the server on the same port (state in Postgres is kept).
Usage: incr_diff.py SERVER_ENV REPO_NAME   (e.g. php-hist-g6); writes JSON to stdout."""
import json, os, signal, subprocess, sys, time
from types import SimpleNamespace
from pathlib import Path
import perf

env = dict(l.strip().split("=", 1) for l in open(sys.argv[1]) if "=" in l and not l.startswith("#"))
name = sys.argv[2]
repos = dict(x.split("=") for x in env["FULLREPO_BENCH_REPOS"].strip('"').split())
base = env["FULLREPO_BENCH_BASE_URL"]; port = int(base.rsplit(":", 1)[1])
idp_pid = int(env["FULLREPO_BENCH_IDP_PID"])
idp_port = int(subprocess.run(["ps", "-o", "args=", "-p", str(idp_pid)], capture_output=True, text=True).stdout.split("http.server")[1].split()[0])
work = Path(env["FULLREPO_BENCH_LOG"]).parent
a = SimpleNamespace(pg_port=int(env["FULLREPO_BENCH_PG_PORT"]), server_bin=str(Path(__file__).resolve().parents[2] / "cli/target/release/fullrepo-server"), port=port, idp_port=idp_port, work=str(work))
a.server_bin = os.environ.get("SERVER_BIN", a.server_bin)
b = perf.Bench(a); b.pat = env["FULLREPO_BENCH_PAT"]; b.email = env["FULLREPO_BENCH_EMAIL"]
b.idp = SimpleNamespace(pid=idp_pid); b.idp_port = idp_port; b.issuer = f"http://127.0.0.1:{idp_port}/realms/iso"
key = repos[name]; rid = b.repo_id(key); commit = b.tip(rid)
full = b.snapshot_json(rid, commit); fsnap = b.snapshot(rid, commit)
parent = perf.psql(f"select parent_commit_id from fullrepo_commits where repository_id={rid} and commit_id='{commit}'")
# the stored graph of the tip is from-scratch; make sure the parent's graph exists (built on demand), then rebuild the tip from it
try: os.kill(int(env["FULLREPO_BENCH_SERVER_PID"]), signal.SIGTERM) if int(env["FULLREPO_BENCH_SERVER_PID"]) > 1 else None
except ProcessLookupError: pass
time.sleep(3)
b.start_server()
b.wait_graph(key, rid, parent)
perf.psql(f"delete from fullrepo_graph_snapshots where repository_id={rid} and commit_id='{commit}'")
os.kill(b.srv.pid, signal.SIGTERM); time.sleep(3)
b.start_server()
snap = b.wait_graph(key, rid, commit)
inc = b.snapshot_json(rid, commit)
out = {"repo": name, "commit": commit, "incremental_built_from": snap["built_from"], "identical": inc == full, "full_stats": fsnap["stats"], "incremental_stats": snap["stats"]}
if inc != full:
    ji, jf = json.loads(inc), json.loads(full)
    diffs = []
    for path, ei in ji["files"].items():
        ef = jf["files"][path]
        if ei != ef:
            d = {"path": path, "fields": sorted(k for k in set(ei) | set(ef) if ei.get(k) != ef.get(k))}
            for fld in d["fields"]:
                vi, vf = ei.get(fld), ef.get(fld)
                if isinstance(vi, dict) and isinstance(vf, dict):
                    d[fld] = {}
                    for sub in sorted(set(vi) | set(vf)):
                        if vi.get(sub) != vf.get(sub):
                            li, lf = vi.get(sub), vf.get(sub)
                            if isinstance(li, list) and isinstance(lf, list):
                                d[fld][sub] = {"only_incremental": [x for x in li if x not in lf][:5], "only_full": [x for x in lf if x not in li][:5], "len": [len(li), len(lf)]}
                            else:
                                d[fld][sub] = {"incremental": str(li)[:300], "full": str(lf)[:300]}
            diffs.append(d)
    out["differing_files"] = len(diffs); out["first_differing_files"] = diffs[:5]
    out["differing_top_level"] = [k for k in set(ji) | set(jf) if k != "files" and ji.get(k) != jf.get(k)]
print(json.dumps(out, indent=1))
# keep the stack usable: new server pid
env_path = Path(sys.argv[1]); txt = env_path.read_text().replace(f"FULLREPO_BENCH_SERVER_PID={env['FULLREPO_BENCH_SERVER_PID']}", f"FULLREPO_BENCH_SERVER_PID={b.srv.pid}"); env_path.write_text(txt)
