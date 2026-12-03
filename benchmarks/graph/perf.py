#!/usr/bin/env python3
"""M5 section 3: server resources and incremental indexing (live release server + Postgres).

Usage:
  perf.py --work DIR --out DIR [--server-bin P] [--cli-bin P] [--pg-port 55433] [--history-project NAME --history-repo GIT_DIR --history-commits 30]
          NAME=PATH [NAME=PATH ...]

Projects are read-only: each is copied (with the indexer exclusions) into DIR/<name>/wt and pushed from there.
Nothing here is specific to a project; names/paths are arguments. Python 3 stdlib + docker + openssl + zstd + git.
Leaves server, fake IdP and Postgres running; writes DIR/../server.env (see --env-file).
"""
import argparse, base64, hashlib, http.client, json, os, random, shutil, signal, socket, statistics
import subprocess, sys, tempfile, threading, time, urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
VCS_DIRS = {".git", ".vcs", ".fullrepo", ".hg", ".svn"}
EXCLUDED_DIRS = {".git", ".vcs", ".fullrepo", ".hg", ".svn", "vendor", "node_modules", "dist", "build", "bin", "obj", "target", "storage", ".venv", "venv"}
MAX_BYTES = 1 << 20
SUPPORTED = {".php", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".rs", ".py", ".cs"}
PG_NAME = "fullrepo-bench-pg"
PG_USER = "fullrepo_user"
DB = "fullrepo_bench2"


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, file=sys.stderr, flush=True)


def free_port():
    s = socket.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close(); return p


def sh(cmd, **kw):
    return subprocess.run(cmd, check=True, capture_output=True, text=True, **kw).stdout


# ------------------------------------------------------------------ project copy
def is_binary(path):
    with open(path, "rb") as f:
        return b"\0" in f.read(8192)


def keep_file(path: Path):
    try:
        st = path.lstat()
    except OSError:
        return False
    if not path.is_file() or path.is_symlink() or st.st_size > MAX_BYTES:
        return False
    return not is_binary(path)


EXTRA_EXCLUDES = set()  # per-project extra directory names (NAME=PATH;exclude=a,b)


def walk_filtered(src: Path):
    """Yield relative paths (posix) of the files the search indexer would consider."""
    for dp, dns, fns in os.walk(src):
        dns[:] = sorted(d for d in dns if d not in EXCLUDED_DIRS and d not in EXTRA_EXCLUDES)
        for fn in sorted(fns):
            p = Path(dp) / fn
            if keep_file(p):
                yield p.relative_to(src).as_posix()


def git_file_set(src: Path):
    """`git ls-files -co --exclude-standard` (tracked + untracked-not-ignored), relative to src; None if src is not in a git work tree."""
    r = subprocess.run(["git", "-C", str(src), "ls-files", "-co", "--exclude-standard", "-z"], capture_output=True)
    if r.returncode != 0:
        return None
    return sorted({f for f in r.stdout.decode("utf-8", "surrogateescape").split("\0") if f})


def all_files(src: Path):
    out = set()
    for dp, dns, fns in os.walk(src):
        dns[:] = [d for d in dns if d not in VCS_DIRS]
        for fn in fns:
            out.add((Path(dp) / fn).relative_to(src).as_posix())
    return out


ENV_TEMPLATE_SUFFIXES = (".example", ".sample", ".template", ".dist", ".tpl")


def assert_no_env(paths, tracked=()):
    """Secrets guard: no `.env*` file may be copied, except template-style names (.env.example ...) and files
    committed to git (tracked, e.g. a test fixture of a public repository)."""
    tracked = set(tracked)
    bad = [p for p in paths if Path(p).name.startswith(".env") and not Path(p).name.endswith(ENV_TEMPLATE_SUFFIXES) and p not in tracked]
    if bad:
        raise SystemExit(f"refusing to copy secret-looking files ({len(bad)}): {bad[:5]}")


def select_files(src: Path):
    """Project file set: git ls-files rule for git work trees (else a plain walk), VCS dirs dropped, then the indexer filters.
    Returns (kept_paths, report)."""
    git = git_file_set(src)
    everything = all_files(src)
    if git is None:
        base = sorted(everything); ignored = []
    else:
        base = [f for f in git if not (set(Path(f).parts) & VCS_DIRS) and (src / f).exists()]
        ignored = sorted(everything - set(base))
    kept = [f for f in base if not (set(Path(f).parts[:-1]) & (EXCLUDED_DIRS | EXTRA_EXCLUDES)) and keep_file(src / f)]
    tr = subprocess.run(["git", "-C", str(src), "ls-files", "-z"], capture_output=True)
    tracked = [f for f in tr.stdout.decode("utf-8", "surrogateescape").split("\0") if f] if tr.returncode == 0 else []
    assert_no_env(kept, tracked)
    top = {}
    for f in ignored:
        parts = Path(f).parts
        k = "/".join(parts[:2]) if len(parts) > 2 else parts[0]
        top[k] = top.get(k, 0) + 1
    rep = {"rule": "git ls-files -co --exclude-standard" if git is not None else "directory walk", "taken_by_rule": len(base),
           "dropped_by_ignore_rule": len(ignored), "top_ignored_dirs": sorted(top.items(), key=lambda kv: -kv[1])[:8],
           "dropped_by_indexer_filters": len(base) - len(kept), "files_kept": len(kept)}
    return kept, rep


def copy_filtered(src: Path, dst: Path):
    kept, rep = select_files(src)
    for rel in kept:
        d = dst / rel
        d.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src / rel, d)
    return len(kept), rep


def sync_tree(src: Path, dst: Path):
    """Make dst (minus .fullrepo) equal to the filtered src; return number of changed (added/modified/deleted) files."""
    want = set(walk_filtered(src))
    assert_no_env(want)
    have = set()
    for dp, dns, fns in os.walk(dst):
        dns[:] = [d for d in dns if d != ".fullrepo"]
        for fn in fns:
            have.add((Path(dp) / fn).relative_to(dst).as_posix())
    changed = 0
    for rel in have - want:
        (dst / rel).unlink(); changed += 1
    for rel in want:
        s, d = src / rel, dst / rel
        if rel not in have or d.read_bytes() != s.read_bytes():
            d.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(s, d); changed += 1
    return changed


# ------------------------------------------------------------------ infra
class Rss(threading.Thread):
    def __init__(self, pid_fn):
        super().__init__(daemon=True)
        self.pid_fn, self.samples, self.stop = pid_fn, [], False

    def run(self):
        while not self.stop:
            try:
                out = subprocess.run(["ps", "-o", "rss=", "-p", str(self.pid_fn())], capture_output=True, text=True).stdout.strip()
                if out:
                    self.samples.append((time.time(), int(out) / 1024.0))
            except Exception:
                pass
            time.sleep(0.2)

    def window(self, t0, t1):
        return [v for t, v in self.samples if t0 <= t <= t1]


def psql(sql, fmt=True):
    cmd = ["docker", "exec", "-i", PG_NAME, "psql", "-U", PG_USER, "-d", DB, "-v", "ON_ERROR_STOP=1", "-qAt", "-F", "|", "-c", sql]
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout.strip()


def jwt(sub, email, issuer):
    now = int(time.time())
    b = lambda d: base64.urlsafe_b64encode(d).rstrip(b"=")
    head = b(json.dumps({"alg": "RS256", "typ": "JWT", "kid": "test-key-1"}).encode())
    body = b(json.dumps({"iss": issuer, "sub": sub, "aud": ["fullrepo-api"], "typ": "Bearer", "iat": now, "exp": now + 3600,
                         "email": email, "email_verified": True, "name": "Bench User"}).encode())
    signing = head + b"." + body
    sig = subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(ROOT / "contract-tests/fixtures/test-rsa.pem")],
                         input=signing, capture_output=True, check=True).stdout
    return (signing + b"." + b(sig)).decode()


class Api:
    def __init__(self, base, token):
        self.u = urllib.parse.urlparse(base); self.token = token; self.c = None

    def get(self, path, params=None):
        q = ("?" + urllib.parse.urlencode(params)) if params else ""
        for attempt in (0, 1):
            try:
                if self.c is None:
                    self.c = http.client.HTTPConnection(self.u.hostname, self.u.port, timeout=300)
                t = time.perf_counter()
                self.c.request("GET", path + q, headers={"Authorization": "Bearer " + self.token})
                r = self.c.getresponse(); body = r.read()
                ms = (time.perf_counter() - t) * 1000
                return r.status, body, ms
            except (http.client.HTTPException, OSError):
                self.c = None
                if attempt: raise

    def json(self, path, params=None):
        st, body, ms = self.get(path, params)
        try:
            return st, json.loads(body), ms
        except ValueError:
            return st, body, ms


def pct(xs, p):
    xs = sorted(xs)
    if not xs: return None
    k = (len(xs) - 1) * p / 100
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def summarize_rss(vals):
    if not vals: return {"peak_mb": None, "median_mb": None}
    return {"peak_mb": round(max(vals), 1), "median_mb": round(statistics.median(vals), 1)}


class Bench:
    def __init__(self, a):
        self.a = a
        self.work = Path(a.work)
        self.srv = None
        self.idp = None
        self.rss = Rss(lambda: self.srv.pid)
        self.stops = []

    # --- lifecycle
    def start_pg(self):
        if self.a.reuse_pg:
            subprocess.run(["docker", "exec", PG_NAME, "psql", "-U", PG_USER, "-d", "postgres", "-c", f"DROP DATABASE IF EXISTS {DB}"], check=True, capture_output=True)
            subprocess.run(["docker", "exec", PG_NAME, "psql", "-U", PG_USER, "-d", "postgres", "-c", f"CREATE DATABASE {DB}"], check=True, capture_output=True)
            return
        subprocess.run(["docker", "rm", "-f", PG_NAME], capture_output=True)
        sh(["docker", "run", "-d", "--name", PG_NAME, "-p", f"127.0.0.1:{self.a.pg_port}:5432", "-e", f"POSTGRES_USER={PG_USER}",
            "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", f"POSTGRES_DB={DB}", "postgres:17"])
        for _ in range(120):
            r = subprocess.run(["docker", "exec", PG_NAME, "pg_isready", "-U", PG_USER, "-d", DB], capture_output=True)
            if r.returncode == 0:
                time.sleep(2)
                if subprocess.run(["docker", "exec", PG_NAME, "pg_isready", "-U", PG_USER, "-d", DB], capture_output=True).returncode == 0:
                    return
            time.sleep(1)
        raise SystemExit("postgres did not start")

    def start_idp(self):
        if self.idp: return
        self.idp_port = self.a.idp_port or free_port()
        self.idp = subprocess.Popen([sys.executable, "-m", "http.server", str(self.idp_port), "--bind", "127.0.0.1"],
                                    cwd=ROOT / "contract-tests/fixtures/idp", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                    start_new_session=True)
        self.issuer = f"http://127.0.0.1:{self.idp_port}/realms/iso"
        time.sleep(1)

    def start_server(self, extra_env=None):
        if extra_env is not None: self.extra_env = extra_env
        self.start_idp()
        self.port = self.a.port or free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        (self.work / "blobs").mkdir(parents=True, exist_ok=True)
        env = dict(os.environ, FULLREPO_DATABASE_URL=f"postgres://{PG_USER}@127.0.0.1:{self.a.pg_port}/{DB}", FULLREPO_PORT=str(self.port),
                   FULLREPO_AUTH_ISSUER=self.issuer, FULLREPO_PUBLIC_BASE_URL=self.base, FULLREPO_AUTH_COOKIE_SECURE="false",
                   FULLREPO_BLOB_PATH=str(self.work / "blobs"), FULLREPO_BLOB_DIR=str(self.work / "blobs"), **getattr(self, "extra_env", {}))
        logf = open(self.work / "server.log", "ab")
        self.srv = subprocess.Popen([self.a.server_bin], env=env, stdout=logf, stderr=subprocess.STDOUT, start_new_session=True)
        for _ in range(240):
            if self.srv.poll() is not None:
                raise SystemExit("server exited; see " + str(self.work / "server.log"))
            try:
                c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=2); c.request("GET", "/api/auth/self"); c.getresponse().read(); c.close()
                break
            except OSError:
                time.sleep(0.5)
        self.start_time = time.time()
        if not self.rss.is_alive():
            self.rss.start()

    def stop_server(self, timeout=10):
        """SIGTERM, wait `timeout` s, then SIGKILL. Records how long the stop took (and whether SIGKILL was needed)."""
        t = time.time()
        self.srv.send_signal(signal.SIGTERM)
        killed = False
        try: self.srv.wait(timeout)
        except subprocess.TimeoutExpired:
            killed = True; self.srv.kill(); self.srv.wait()
        self.stops.append({"sigterm_wait_s": round(time.time() - t, 2), "needed_sigkill": killed, "slow_over_10s": (time.time() - t) > 10})

    def cleanup(self):
        for p in (self.srv, self.idp):
            if p is not None and p.poll() is None:
                p.terminate()
                try: p.wait(10)
                except subprocess.TimeoutExpired: p.kill()

    def setup_user(self):
        self.email = "bench@bench.test"
        jt = jwt("bench-sub", self.email, self.issuer)
        a = Api(self.base, jt)
        st, _, _ = a.json("/api/auth/self"); assert st == 200, st
        psql(f"UPDATE fullrepo_users SET is_admin=true WHERE email='{self.email}'") if self.has_users_table() else None
        c = http.client.HTTPConnection("127.0.0.1", self.port)
        c.request("POST", "/api/auth/tokens", json.dumps({"tokenName": "bench"}), {"Authorization": "Bearer " + jt, "Content-Type": "application/json"})
        r = c.getresponse(); d = json.loads(r.read()); assert r.status in (200, 201), d
        self.pat = d["rawToken"]
        self.jwt = jt

    def has_users_table(self):
        return psql("select to_regclass('fullrepo_users') is not null") == "t"

    def create_repo(self, name):
        c = http.client.HTTPConnection("127.0.0.1", self.port)
        c.request("POST", "/api/repositories", json.dumps({"name": name}), {"Authorization": "Bearer " + self.jwt, "Content-Type": "application/json"})
        r = c.getresponse(); d = json.loads(r.read()); assert r.status == 201, d
        return d["key"]

    # --- cli
    def cli(self, cwd, *args, check=True):
        env = dict(os.environ, HOME=str(self.work / "home"), FULLREPO_NO_KEYRING="1", FULLREPO_EMAIL=self.email, FULLREPO_TOKEN=self.pat)
        t = time.perf_counter()
        r = subprocess.run([self.a.cli_bin, *args], cwd=cwd, env=env, capture_output=True, text=True)
        ms = (time.perf_counter() - t) * 1000
        if check and r.returncode != 0:
            raise SystemExit(f"cli {args} failed: {r.stdout}{r.stderr}")
        return r, ms

    def new_wt(self, name, key):
        wt = self.work / name / "wt"
        shutil.rmtree(wt.parent, ignore_errors=True)
        wt.mkdir(parents=True)
        (self.work / "home").mkdir(exist_ok=True)
        return wt

    def init_remote(self, wt, key):
        self.cli(wt, "init"); self.cli(wt, "remote-config", "--url", self.base, "--repo", key)

    def commit_push(self, wt, message):
        self.cli(wt, "add", "-A")
        self.cli(wt, "commit", "-m", message)
        _, ms = self.cli(wt, "push")
        return ms

    # --- measurement helpers
    def repo_id(self, key):
        return int(psql(f"select id from fullrepo_repositories where repo_key='{key}'"))

    def tip(self, rid):
        return psql(f"select head_commit_id from fullrepo_branch_heads h join fullrepo_repositories r on r.id=h.repository_id and r.default_branch=h.branch where h.repository_id={rid}")

    def snapshot(self, rid, commit):
        r = psql(f"select built_from, stats::text, octet_length(data) from fullrepo_graph_snapshots where repository_id={rid} and commit_id='{commit}'")
        if not r: return None
        bf, stats, ln = r.split("|", 2)
        return {"built_from": bf or None, "stats": json.loads(stats), "stored_bytes": int(ln)}

    def search_pending(self, key):
        st, d, _ = Api(self.base, self.pat).json(f"/api/repositories/{key}/search", {"q": "a", "type": "path", "limit": 1})
        if st != 200: return None
        return d["index"]

    def wait_done(self, key, rid, commit, t0, timeout=1800):
        """Poll (no graph API call, so nothing triggers a build) until search index complete and the graph snapshot exists."""
        idx_t = graph_t = None; idx = None
        api = Api(self.base, self.pat)
        while time.time() - t0 < timeout:
            if idx_t is None:
                st, d, _ = api.json(f"/api/repositories/{key}/search", {"q": "a", "type": "path", "limit": 1})
                if st == 200 and d["index"].get("pending", 1) == 0:
                    idx_t, idx = time.time(), d["index"]
            snap = self.snapshot(rid, commit)
            if snap is not None and snap["stats"].get("pending", 0) == 0:
                graph_t = time.time()
                if idx_t is None: idx_t = graph_t
                return idx_t - t0, graph_t - t0, snap, idx
            time.sleep(0.25)
        raise SystemExit(f"timeout waiting for {key} {commit}")

    def table_sizes(self):
        names = {"search_blobs": "fullrepo_search_blobs", "search_symbols": "fullrepo_search_symbols", "graph_facts": "fullrepo_graph_facts",
                 "graph_snapshots": "fullrepo_graph_snapshots", "blobs": "fullrepo_blobs", "commits": "fullrepo_commits"}
        return {k: int(psql(f"select pg_total_relation_size('{v}')")) for k, v in names.items()} | {"database": int(psql(f"select pg_database_size('{DB}')"))}

    def repo_counts(self, rid):
        return {
            "search_text_bytes": int(psql(f"select coalesce(sum(octet_length(content)),0) from fullrepo_search_blobs where repository_id={rid}")),
            "search_blobs": int(psql(f"select count(*) from fullrepo_search_blobs where repository_id={rid}")),
            "symbols": int(psql(f"select count(*) from fullrepo_search_symbols s join fullrepo_search_blobs b on b.blob_id=s.blob_id where b.repository_id={rid}")),
            "graph_facts_rows": self.facts_rows(rid),
            "graph_facts_bytes": int(psql(f"select coalesce(sum(octet_length(f.data)),0) from fullrepo_graph_facts f join fullrepo_blobs b on b.id=f.blob_id where b.repository_id={rid}")),
        }

    def facts_rows(self, rid):
        return int(psql(f"select count(*) from fullrepo_graph_facts f join fullrepo_blobs b on b.id=f.blob_id where b.repository_id={rid}"))

    def snapshot_json(self, rid, commit):
        hexd = psql(f"select encode(data,'hex') from fullrepo_graph_snapshots where repository_id={rid} and commit_id='{commit}'")
        raw = subprocess.run(["zstd", "-dc"], input=bytes.fromhex(hexd), capture_output=True, check=True).stdout
        return raw

    # --- per project
    def push_project(self, name, src, results):
        key = self.create_repo(name)
        rid = self.repo_id(key)
        wt = self.new_wt(name, key)
        t = time.time()
        files, file_set = copy_filtered(Path(src), wt)
        log(name, "file set", json.dumps(file_set))
        copy_s = time.time() - t
        nbytes = sum((wt / r).stat().st_size for r in walk_filtered(wt) if not r.startswith(".fullrepo/"))
        log(name, "copied", files, "files", nbytes, "bytes")
        before = self.table_sizes()
        self.init_remote(wt, key)
        t0 = time.time()
        push_ms = self.commit_push(wt, f"bench import {name}")
        t_push = time.time()
        commit = self.tip(rid)
        idx_s, graph_s, snap, idx = self.wait_done(key, rid, commit, t0)
        t_ready = time.time()
        log(name, f"push {push_ms:.0f}ms index {idx_s:.1f}s graph ready {graph_s:.1f}s stats {snap['stats']}")
        time.sleep(5)  # let background work settle; steady RSS = median over the following 10 s
        t_settle = time.time(); time.sleep(10)
        steady = summarize_rss(self.rss.window(t_settle, time.time()))
        peak = summarize_rss(self.rss.window(t0, t_ready))
        after = self.table_sizes(); log(name, "sizes done")
        res = {
            "repo_key": key, "repo_id": rid, "commit": commit, "files_copied": files, "file_set": file_set, "source_bytes": nbytes,
            "push_ms": round(push_ms), "index_done_s": round(idx_s, 2), "graph_ready_s": round(graph_s, 2),
            "graph_build_ms": snap["stats"].get("millis"), "graph_stats": snap["stats"], "built_from": snap["built_from"],
            "search_index": idx, "rss_during_import": peak, "rss_steady": steady,
            "db_delta_bytes": {k: after[k] - before[k] for k in after}, "per_repo": self.repo_counts(rid),
        }
        log(name, "measured sizes"); raw = self.snapshot_json(rid, commit)
        res["graph_stored_compressed_bytes"] = snap["stored_bytes"]
        res["graph_stored_json_bytes"] = len(raw)
        # graph status + cache
        api = Api(self.base, self.pat)
        st, d, _ = api.json(f"/api/repositories/{key}/graph/status")
        res["graph_status"] = {"http": st, "status": d.get("status") if isinstance(d, dict) else None, "coverage": d.get("coverage") if isinstance(d, dict) else None}
        res["cache"] = self.cache_metrics()
        log(name, "latencies"); res["latency"] = self.latencies(key, wt, commit); log(name, "latencies done")
        results[name] = res
        return key, wt, rid

    def cache_metrics(self):
        st, d, _ = Api(self.base, self.jwt).json("/api/admin/graph/cache")
        return d if st == 200 else {"http": st}

    def latencies(self, key, wt, commit, n=200):
        # A short-lived JWT is used for the query loops: PAT verification is far more expensive per request
        # (measured separately below as pat_overhead) and would hide the graph cost.
        api = Api(self.base, jwt("bench-sub", self.email, self.issuer))
        base = f"/api/repositories/{key}"
        rnd = random.Random(42)
        files = [f for f in walk_filtered(wt) if Path(f).suffix in SUPPORTED and not f.startswith(".fullrepo")]
        rnd.shuffle(files)
        # files with graph data and at least one symbol; collect (path, symbol) pairs
        chosen, pairs = [], []
        for f in files:
            st, d, _ = api.json(base + "/graph/file", {"path": f})
            if st != 200 or not isinstance(d, dict): continue
            allsyms = [s for s in (d.get("symbols") or []) if isinstance(s, dict) and s.get("name")]
            syms = [s for s in allsyms if sum(1 for o in allsyms if o["name"] == s["name"]) == 1]
            chosen.append(f)
            if syms:
                s = rnd.choice(syms)
                pairs.append((f, s.get("qualifiedName") or s["name"], s["name"]))
            if len(chosen) >= 40 and len(pairs) >= 20: break
        out = {"sample_files": len(chosen), "sample_symbols": len(pairs)}
        if not chosen: return out
        words = [p[2] for p in pairs] or ["main"]

        def run(label, fn):
            for i in range(10): fn(i)  # warm-up
            ms, sizes, codes = [], [], set()
            for i in range(n):
                st, body, t = fn(i)
                ms.append(t); sizes.append(len(body)); codes.add(st)
            out[label] = {"n": n, "p50_ms": round(pct(ms, 50), 2), "p95_ms": round(pct(ms, 95), 2), "max_ms": round(max(ms), 2),
                          "avg_bytes": round(sum(sizes) / n), "http": sorted(codes)}

        run("graph_map", lambda i: api.get(base + "/graph/map", {"depth": 2}))
        run("graph_file", lambda i: api.get(base + "/graph/file", {"path": chosen[i % len(chosen)]}))
        if pairs:
            run("graph_symbol", lambda i: api.get(base + "/graph/symbol", {"path": pairs[i % len(pairs)][0], "name": pairs[i % len(pairs)][1]}))
            run("graph_impact_symbol", lambda i: api.get(base + "/graph/impact", {"symbol": f"{pairs[i % len(pairs)][0]}#{pairs[i % len(pairs)][1]}"}))
        run("graph_impact_paths", lambda i: api.get(base + "/graph/impact", {"paths": chosen[i % len(chosen)]}))
        run("search_code", lambda i: api.get(base + "/search", {"q": words[i % len(words)], "type": "code", "limit": 20}))
        run("search_symbol", lambda i: api.get(base + "/search", {"q": words[i % len(words)], "type": "symbol", "limit": 20}))
        pat = Api(self.base, self.pat)
        n_before = n; n = 50
        run("graph_map_with_pat_auth", lambda i: pat.get(base + "/graph/map", {"depth": 2}))
        return out

    # --- history replay
    def replay(self, name, git_dir, ncommits, results):
        git_dir = Path(git_dir)
        revs = sh(["git", "-C", str(git_dir), "rev-list", "--first-parent", "-n", str(ncommits + 1), "HEAD"]).split()
        revs.reverse()  # oldest first: revs[0] is the base state, revs[1:] are the replayed commits
        key = self.create_repo(name)
        rid = self.repo_id(key)
        wt = self.new_wt(name, key)
        tmp = self.work / name / "export"

        def export(rev):
            shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir(parents=True)
            p = subprocess.Popen(["git", "-C", str(git_dir), "archive", rev], stdout=subprocess.PIPE)
            subprocess.run(["tar", "-x", "-C", str(tmp)], stdin=p.stdout, check=True); p.wait()

        export(revs[0]); sync_tree(tmp, wt); self.init_remote(wt, key)
        t0 = time.time(); self.commit_push(wt, f"base {revs[0][:10]}")
        commit = self.tip(rid)
        base_idx, base_graph, snap, _ = self.wait_done(key, rid, commit, t0)
        log(name, "base", revs[0][:10], f"graph {base_graph:.1f}s", snap["stats"])
        steps = [{"step": 0, "git": revs[0], "commit": commit, "changed_files": None, "full": True, "index_done_s": round(base_idx, 2),
                  "graph_ready_s": round(base_graph, 2), "graph_build_ms": snap["stats"].get("millis"), "built_from": snap["built_from"],
                  "relinked": snap["stats"].get("relinked"), "files": snap["stats"].get("files"), "edges": snap["stats"].get("edges"),
                  "facts_extracted": self.facts_rows(rid), "stored_bytes": snap["stored_bytes"]}]
        tr0 = time.time()
        for i, rev in enumerate(revs[1:], 1):
            export(rev)
            changed = sync_tree(tmp, wt)
            facts_before = self.facts_rows(rid)
            msg = sh(["git", "-C", str(git_dir), "log", "-1", "--format=%s", rev]).strip()[:100]
            t0 = time.time()
            if changed == 0:
                self.cli(wt, "commit", "--allow-empty", "-m", f"{rev[:10]} {msg}"); _, push_ms = self.cli(wt, "push")
            else:
                push_ms = self.commit_push(wt, f"{rev[:10]} {msg}")
            commit = self.tip(rid)
            idx_s, graph_s, snap, _ = self.wait_done(key, rid, commit, t0)
            st = snap["stats"]
            steps.append({"step": i, "git": rev, "commit": commit, "changed_files": changed, "full": snap["built_from"] is None,
                          "push_ms": round(push_ms), "index_done_s": round(idx_s, 2), "graph_ready_s": round(graph_s, 2),
                          "graph_build_ms": st.get("millis"), "built_from": snap["built_from"], "relinked": st.get("relinked"),
                          "files": st.get("files"), "analyzed": st.get("analyzed"), "edges": st.get("edges"),
                          "facts_extracted": self.facts_rows(rid) - facts_before, "stored_bytes": snap["stored_bytes"]})
            log(name, i, rev[:8], "changed", changed, "push", round(push_ms), "ms graph", st.get("millis"), "ms relinked", st.get("relinked"), "facts", steps[-1]["facts_extracted"])
        tr1 = time.time()
        shutil.rmtree(tmp, ignore_errors=True)
        rep = steps[1:]
        if not rep: raise SystemExit(f"{git_dir} has only {len(revs)} commit(s) on the first-parent chain; nothing to replay")
        inc_steps = [s for s in rep if not s["full"]]
        results[name + "_replay"] = {
            "repo_key": key, "repo_id": rid, "base_git": revs[0], "final_git": revs[-1], "final_commit": commit, "steps": steps,
            "summary": {
                "commits": len(rep), "incremental_builds": sum(1 for s in rep if not s["full"]),
                "push_ms_p50": round(pct([s["push_ms"] for s in rep], 50)), "push_ms_max": max(s["push_ms"] for s in rep),
                "graph_ms_p50": pct([s["graph_build_ms"] for s in rep], 50), "graph_ms_max": max(s["graph_build_ms"] for s in rep),
                "base_full_graph_ms": steps[0]["graph_build_ms"], "relinked_p50": pct([s["relinked"] for s in rep], 50),
                "relinked_max": max(s["relinked"] for s in rep), "files": rep[-1]["files"],
                "rss_replay": summarize_rss(self.rss.window(tr0, tr1)),
                "incremental_only": ({"n": len(inc_steps), "graph_ms_p50": pct([s["graph_build_ms"] for s in inc_steps], 50),
                                      "graph_ms_max": max(s["graph_build_ms"] for s in inc_steps), "relinked_p50": pct([s["relinked"] for s in inc_steps], 50),
                                      "relinked_max": max(s["relinked"] for s in inc_steps)} if inc_steps else None),
            },
        }
        return key, rid, commit

    # --- incremental == full
    def wait_graph(self, key, rid, commit, timeout=1800):
        api = Api(self.base, self.pat); deadline = time.time() + timeout
        while time.time() < deadline:
            api.json(f"/api/repositories/{key}/graph/status", {"ref": commit})  # starts the build once the index is complete
            snap = self.snapshot(rid, commit)
            if snap and snap["stats"].get("pending", 0) == 0: return snap
            time.sleep(1)
        raise SystemExit("graph build did not finish")

    def restart(self):
        self.stop_server(); self.start_server()

    def compare(self, key, rid, commit, results, label):
        """Incremental graph of `commit` vs a from-scratch build, decompressed JSON byte for byte."""
        inc_snap = self.snapshot(rid, commit)
        out = {"commit": commit, "natural_built_from": inc_snap["built_from"]}
        if inc_snap["built_from"] is None:
            # The stored graph came from a completion rebuild of a partial one (see summary). Rebuild it from its ancestor only:
            # drop just this snapshot (the ancestor's stays), restart (empty in-memory cache) and let the server build it on demand.
            psql(f"delete from fullrepo_graph_snapshots where repository_id={rid} and commit_id='{commit}'")
            self.restart()
            inc_snap = self.wait_graph(key, rid, commit)
            out["forced_incremental_rebuild"] = True
        inc = self.snapshot_json(rid, commit)
        out.update({"incremental_built_from": inc_snap["built_from"], "incremental_stats": inc_snap["stats"], "incremental_json_bytes": len(inc)})
        if inc_snap["built_from"] is None:
            out["error"] = "could not obtain an incrementally built graph"
        # scratch rebuild: no snapshots (no ancestor) and no cached facts for this repository; restart so the in-memory cache is empty
        psql(f"delete from fullrepo_graph_snapshots where repository_id={rid}")
        psql(f"delete from fullrepo_graph_facts where blob_id in (select id from fullrepo_blobs where repository_id={rid})")
        self.restart()
        t0 = time.time()
        full_snap = self.wait_graph(key, rid, commit)
        full = self.snapshot_json(rid, commit)
        out.update({"full_built_from": full_snap["built_from"], "full_json_bytes": len(full), "full_stats": full_snap["stats"],
                    "full_wall_s": round(time.time() - t0, 1), "identical": inc == full, "sha256_incremental": hashlib.sha256(inc).hexdigest(),
                    "sha256_full": hashlib.sha256(full).hexdigest()})
        if inc != full:
            out["first_difference"] = first_difference(inc, full)
        results["incremental_equals_full_" + label] = out
        log("incremental == full", label, out["identical"])
        return out


def first_difference(a: bytes, b: bytes):
    ja, jb = json.loads(a), json.loads(b)
    d = {"first_differing_byte": next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))}
    for k in sorted(set(ja) | set(jb)):
        if k == "files": continue
        if ja.get(k) != jb.get(k):
            d.setdefault("top_level_keys_differing", []).append(k)
    fa, fb = ja.get("files", {}), jb.get("files", {})
    ka, kb = list(fa), list(fb)
    d["file_order_equal"] = ka == kb
    d["only_in_incremental"] = [k for k in ka if k not in fb][:20]
    d["only_in_full"] = [k for k in kb if k not in fa][:20]
    for k in ka:
        if k in fb and fa[k] != fb[k]:
            ea, eb = fa[k], fb[k]
            fields = sorted(f for f in set(ea) | set(eb) if ea.get(f) != eb.get(f))
            d["first_differing_file"] = k
            d["differing_fields"] = fields
            d["incremental_entry"] = json.dumps(ea)[:1500]
            d["full_entry"] = json.dumps(eb)[:1500]
            break
    return d


def to_md(res):
    L = ["# Graph server resources and incremental indexing (M5 section 3)", "",
         f"Date {res['meta']['date']}; release build; Postgres 17 (disk-backed container); default server config (search/graph interval 2000 ms, so index/graph times have about 2 s resolution).", "",
         "## Import (one commit per project)", "",
         "| project | files | source MB | push ms | index done s | graph ready s | graph build ms | RSS peak MB | RSS steady MB | graph json MB (zstd MB) | edges |",
         "|---|---|---|---|---|---|---|---|---|---|---|"]
    projects = [k for k in res if k != "meta" and not k.startswith("incremental_equals_full") and not k.endswith("_replay")]
    for k in projects:
        r = res[k]; s = r["graph_stats"]
        L.append(f"| {k} | {s.get('files')} | {r['source_bytes']/1e6:.1f} | {r['push_ms']} | {r['index_done_s']} | {r['graph_ready_s']} | {r['graph_build_ms']} | "
                 f"{r['rss_during_import']['peak_mb']} | {r['rss_steady']['median_mb']} | {r['graph_stored_json_bytes']/1e6:.2f} ({r['graph_stored_compressed_bytes']/1e6:.2f}) | {s.get('edges')} |")
    L += ["", "## Database growth per project (pg_total_relation_size delta, bytes)", "",
          "| project | search_blobs | search_symbols | graph_facts | graph_snapshots | blobs+commits | database |", "|---|---|---|---|---|---|---|"]
    for k in projects:
        d = res[k]["db_delta_bytes"]
        L.append(f"| {k} | {d['search_blobs']:,} | {d['search_symbols']:,} | {d['graph_facts']:,} | {d['graph_snapshots']:,} | {d['blobs']+d['commits']:,} | {d['database']:,} |")
    L += ["", "## Query latency (warm, 200 requests, sequential, ms p50 / p95)", "",
          "| project | map | file | symbol | impact (paths) | impact (symbol) | search code | search symbol |", "|---|---|---|---|---|---|---|---|"]
    cell = lambda lat, k: (f"{lat[k]['p50_ms']} / {lat[k]['p95_ms']}" if k in lat else "-")
    for k in projects:
        lat = res[k]["latency"]
        L.append(f"| {k} | " + " | ".join(cell(lat, x) for x in ["graph_map", "graph_file", "graph_symbol", "graph_impact_paths", "graph_impact_symbol", "search_code", "search_symbol"]) + " |")
    L += ["", "## Graph cache metrics after each project", ""]
    for k in projects:
        L.append(f"- {k}: `{json.dumps(res[k]['cache'])}`")
    for k in [x for x in res if x.endswith("_replay")]:
        r = res[k]; s = r["summary"]
        L += ["", f"## Incremental replay ({k}, last {s['commits']} commits)", "",
              f"Base {r['base_git'][:10]} pushed first (full build {s['base_full_graph_ms']} ms); then {s['commits']} commits, {s['incremental_builds']} built incrementally.",
              f"Push latency p50 {s['push_ms_p50']} ms, max {s['push_ms_max']} ms. Graph build p50 {s['graph_ms_p50']} ms, max {s['graph_ms_max']} ms. Relinked p50 {s['relinked_p50']}, max {s['relinked_max']} of {s['files']} files. RSS during replay {s['rss_replay']}. Steps whose stored graph has a base (built_from set): {s['incremental_only']}.", "",
              "| # | git | changed files | push ms | graph build ms | relinked | facts extracted | built from | graph ready s |", "|---|---|---|---|---|---|---|---|---|"]
        for st in r["steps"][1:]:
            L.append(f"| {st['step']} | {st['git'][:8]} | {st['changed_files']} | {st['push_ms']} | {st['graph_build_ms']} | {st['relinked']} | {st['facts_extracted']} | {'full' if st['full'] else 'incremental'} | {st['graph_ready_s']} |")
    for ek in [x for x in res if x.startswith("incremental_equals_full_")]:
        e = res[ek]
        L += ["", f"## Incremental == full ({ek[len('incremental_equals_full_'):]})", "", f"Final commit {e['commit']}. Natural built_from `{e['natural_built_from']}`" + (" (completion rebuild of a partial graph; incremental rebuilt from its ancestor for the comparison)" if e.get("forced_incremental_rebuild") else "") + f". Incremental built from `{e['incremental_built_from']}`; scratch rebuild (no ancestor snapshot, facts deleted, server restarted) built from `{e['full_built_from']}`.",
              f"Decompressed JSON: incremental {e['incremental_json_bytes']:,} bytes, full {e['full_json_bytes']:,} bytes. **Identical: {e['identical']}**.",
              f"sha256 incremental `{e['sha256_incremental']}`, full `{e['sha256_full']}`."]
        if not e["identical"]:
            L += ["", "First difference:", "```", json.dumps(e.get("first_difference"), indent=2), "```"]
    L += ["", "## Method notes and limitations", "",
          "- Index time = until `search` reports `index.pending == 0`; graph ready = the snapshot row exists (polled in the database every 250 ms, so polling never triggers a build). Times are measured from the start of `fullrepo push`.",
          "- RSS = `ps -o rss` of the server pid every 200 ms. Peak = max between push start and graph ready; steady = median over 10 s after 5 s idle.",
          "- DB size per project = delta of `pg_total_relation_size` over the whole import (includes indexes and TOAST; gin pending lists may add noise). Tables are shared by all projects.",
          "- Latency client is a single keep-alive connection, sequential, 10 warm-up requests, loopback; files/symbols sampled with a fixed seed from the project.",
          "- Replay: base = tree of commit HEAD~N (first-parent chain) pushed as a full build, then N commits; each tree exported with `git archive` and filtered by the same exclusions as the import (so changed files counts are after filtering).",
          "- `built_from = null` after a replay push means the stored graph was a full-relink build: when the default-branch graph builder (2 s poll) runs before the search index of the push is complete it stores a partial graph, and the completion rebuild starts from that partial graph of the same commit, so no ancestor is used. The `graph_interval_6s` replay avoids that race.",
          "- Incremental == full: scratch rebuild after deleting every snapshot and graph facts of the repository and restarting the server (in-memory cache empty); compared decompressed zstd JSON bytes."]
    return "\n".join(L) + "\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", required=True); ap.add_argument("--out", required=True)
    ap.add_argument("--server-bin", default=str(ROOT / "cli/target/release/fullrepo-server"))
    ap.add_argument("--cli-bin", default=str(ROOT / "cli/target/release/fullrepo"))
    ap.add_argument("--pg-port", type=int, default=55433); ap.add_argument("--port", type=int, default=0); ap.add_argument("--idp-port", type=int, default=0)
    ap.add_argument("--db", default=DB); ap.add_argument("--reuse-pg", action="store_true", help="use the running container PG_NAME: only create --db in it (never removes the container)")
    ap.add_argument("--env-file"); ap.add_argument("--history-project"); ap.add_argument("--history-repo"); ap.add_argument("--history-commits", type=int, default=30)
    ap.add_argument("projects", nargs="+", help="NAME=PATH")
    a = ap.parse_args()
    global DB
    DB = a.db
    free = shutil.disk_usage("/").free / 2**30
    if free < 10: raise SystemExit(f"only {free:.1f} GiB free")
    Path(a.work).mkdir(parents=True, exist_ok=True); Path(a.out).mkdir(parents=True, exist_ok=True)
    b = Bench(a)
    res = {"meta": {"date": time.strftime("%Y-%m-%d"), "server_bin": a.server_bin, "cli_bin": a.cli_bin, "free_gib_at_start": round(free, 1)}}
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        run_all(a, b, res)
    except BaseException:
        b.cleanup(); raise
    finish(a, b, res)


def run_all(a, b, res):
    b.start_pg(); b.start_server(); b.setup_user()
    log("server", b.base)
    keys = {}
    for spec in a.projects:
        name, path = spec.split("=", 1)
        EXTRA_EXCLUDES.clear()
        if ";exclude=" in path:
            path, ex = path.split(";exclude=", 1); EXTRA_EXCLUDES.update(ex.split(","))
        res["meta"].setdefault("extra_excludes", {})[name] = sorted(EXTRA_EXCLUDES)
        keys[name] = b.push_project(name, path, res)[0]
    if a.history_project:
        src = dict(s.split("=", 1) for s in a.projects)[a.history_project].split(";exclude=")[0]
        EXTRA_EXCLUDES.clear()
        key, rid, commit = b.replay(a.history_project + "-hist", a.history_repo or src, a.history_commits, res)
        keys[a.history_project + "-hist"] = key
        b.compare(key, rid, commit, res, "default_config")
        # Second replay with the graph builder polling slowly (6 s) so that it starts after the search index of each push is complete:
        # isolates incremental behaviour from the partial-graph race seen with the default 2 s intervals.
        b.stop_server(); b.start_server({"FULLREPO_GRAPH_INTERVAL_MS": "6000"})
        key2, rid2, commit2 = b.replay(a.history_project + "-hist-g6", a.history_repo or src, a.history_commits, res)
        keys[a.history_project + "-hist-g6"] = key2
        b.compare(key2, rid2, commit2, res, "graph_interval_6s")
        b.stop_server(); b.start_server({})
        time.sleep(3)
    b.keys = keys


def finish(a, b, res):
    keys = b.keys
    res["meta"]["server_stops"] = b.stops
    res["meta"]["rss_whole_run"] = summarize_rss([v for _, v in b.rss.samples])
    res["meta"]["db_final"] = b.table_sizes()
    (Path(a.out) / "perf.json").write_text(json.dumps(res, indent=2))
    (Path(a.out) / "perf.md").write_text(to_md(res))
    if a.env_file:
        Path(a.env_file).write_text(f"""# FullRepo M5 benchmark server (generated {time.strftime('%F %T')}); not in git.
FULLREPO_BENCH_BASE_URL={b.base}
FULLREPO_BENCH_PAT={b.pat}
FULLREPO_BENCH_EMAIL={b.email}
FULLREPO_BENCH_PG_CONTAINER={PG_NAME}
FULLREPO_BENCH_PG_PORT={a.pg_port}
FULLREPO_BENCH_SERVER_PID={b.srv.pid}
FULLREPO_BENCH_IDP_PID={b.idp.pid}
FULLREPO_BENCH_REPOS="{' '.join(f'{n}={k}' for n, k in keys.items())}"
FULLREPO_BENCH_LOG={Path(a.work) / 'server.log'}
# stop: kill $FULLREPO_BENCH_SERVER_PID $FULLREPO_BENCH_IDP_PID; docker rm -f {PG_NAME}
# restart the server only (keeps data): see benchmarks/graph/README or perf.py start_server env
""")
    log("done")


if __name__ == "__main__":
    main()
