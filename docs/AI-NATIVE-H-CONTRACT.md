# Phase H contract — Smart Search

Shared contract for H1–H4 of `docs/AI-NATIVE-PLAN.md`. Goal: an AI (ChatGPT, Claude via MCP) finds the
right file/symbol/doc/commit/finding **without reading the whole repository**. The server does fast,
exact search; the *semantic* part (understanding what to look for, rephrasing, combining results) is done
by the connected AI — decision 2 ("the brain is the AI"). No embeddings, no pgvector, no external services.
The web UI uses the same REST API.

**Permission rule (decision 5, mandatory):** a search result may only contain what the same caller could
already read through the existing API (`read_file`, `read_doc`, `get_finding`, `get_commit`). Every search
endpoint checks repo **read** permission via `authorized(..., Access::Read)`, exactly like the other read
handlers. If read restrictions per path are added later, search must filter through the same function —
put the per-path check behind one helper `search::visible(policy, path) -> bool` (today: always true after
the repo read check) so there is one place to change.

## H1. Index + full-text

Migration `0012_search.sql`:
```sql
CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- One row per text blob. Filled by a background indexer; deleted together with the blob (gc).
CREATE TABLE fullrepo_search_blobs (
    blob_id       bigint PRIMARY KEY REFERENCES fullrepo_blobs(id) ON DELETE CASCADE,
    repository_id bigint NOT NULL,
    hash          varchar(128) NOT NULL,
    status        varchar(16) NOT NULL CHECK (status IN ('text','binary','too_large','error')),
    content       text,              -- only for status 'text'
    lines         integer,
    indexed_at    timestamp NOT NULL
);
CREATE INDEX search_blobs_repo_hash_idx ON fullrepo_search_blobs (repository_id, hash);
CREATE INDEX search_blobs_content_trgm ON fullrepo_search_blobs USING gin (content gin_trgm_ops);

CREATE TABLE fullrepo_search_symbols (
    blob_id bigint NOT NULL REFERENCES fullrepo_search_blobs(blob_id) ON DELETE CASCADE,
    name    varchar(255) NOT NULL,
    kind    varchar(16) NOT NULL,   -- function|method|class|struct|interface|trait|enum|type|const|module
    line    integer NOT NULL
);
CREATE INDEX search_symbols_blob_idx ON fullrepo_search_symbols (blob_id);
CREATE INDEX search_symbols_name_trgm ON fullrepo_search_symbols USING gin (lower(name) gin_trgm_ops);

CREATE INDEX docs_title_trgm   ON fullrepo_doc_pages USING gin (title gin_trgm_ops);
CREATE INDEX commits_msg_trgm  ON fullrepo_commits   USING gin (message gin_trgm_ops);
```
(Docs content: index whatever column holds the current page content; if content lives only in
`fullrepo_doc_versions`, add a trgm index there. Findings: trgm on `title` is enough; description via ILIKE.)

**Indexer** — new module `src/search.rs`, background task spawned in `main.rs` like `gc::run` /
`webhooks::run` (same `stop` handling):
- Loop: select up to 200 `fullrepo_blobs` rows with no `fullrepo_search_blobs` row (`LEFT JOIN … IS NULL`,
  `ORDER BY id`), read each with the existing blob reader (handles storage/compression like `files::read_blob`),
  classify: size > `fullrepo.search.max-file-bytes` (default 1 MiB) → `too_large`; contains NUL in the
  blob or not valid UTF-8 → `binary`; read error → `error` (logged without content); else `text` + `lines`
  + symbols (H2). Insert in one transaction per batch. Sleep `fullrepo.search.interval-ms` (default 2000) when
  nothing to do. Config `fullrepo.search.enabled` (default true; env `FULLREPO_SEARCH_ENABLED`).
- Indexer never blocks push. Nothing in push/commit code changes.
- Existing blobs on prod get indexed by the same loop after deploy (backfill is automatic).

**Search scope = one snapshot.** Code/path/symbol search runs over the files of one ref (`ref` param, default
= repo default branch), resolved with `load_commit_ref`; the snapshot's `files` map (path → hash) is the
universe. Only hashes in that map are considered; results are reported by **path**, never by hash alone.

`GET /api/repositories/{key}/search` — permission **read**.

| param | values | default |
|---|---|---|
| `q` | 1–200 chars (required, trimmed) | — |
| `type` | `code`, `path`, `symbol`, `docs`, `commits`, `findings`, `all` | `all` |
| `ref` | branch / tag / commit (code, path, symbol only) | default branch |
| `mode` | `text` (literal) or `regex` (code only) | `text` |
| `case` | `true` = case-sensitive | `false` |
| `path` | path prefix filter, e.g. `src/payments/` (code, path, symbol, findings) | — |
| `ext` | comma list of extensions, e.g. `rs,ts` (code, path, symbol) | — |
| `kind` | symbol kind filter (symbol only) | — |
| `limit` | 1–100 per type | 20 (`all`: 5 per type) |
| `offset` | ≥ 0 (single type only; 400 for `all`) | 0 |
| `context` | 0–5 lines around each code match | 2 |

Errors: 400 `invalid_request` with `field` for bad params; invalid regex → 400 `invalid_regex`. Each query
runs with `SET LOCAL statement_timeout` = `fullrepo.search.timeout-ms` (default 3000); timeout → 400
`search_timeout` ("narrow the query").

Matching:
- `code`: Postgres `strpos`/`ILIKE` (text) or `~` / `~*` (regex, validated first with the Rust `regex` crate,
  max 200 chars) on `content`, limited to the snapshot hashes. Line numbers and snippets computed in Rust.
  Per file at most 5 matches returned (`matchCount` = total in file). Order: files with more matches first,
  then path. Snippet lines are cut to 300 chars.
- `path`: case-insensitive substring on snapshot paths (in Rust, no DB). Exact file name match first, then
  shorter paths.
- `symbol`: H2.
- `docs`: non-archived pages, title or current content ILIKE; snippet = first matching line. Fields from Docs.
- `commits`: `message` ILIKE in this repo (all branches), newest first.
- `findings`: title/description/path ILIKE, all statuses, newest first.

Response:
```json
{"query": "charge", "type": "all", "ref": "main", "commit": "<id>",
 "index": {"pending": 0, "skipped": {"binary": 1, "tooLarge": 0, "error": 0, "generated": 0},
           "skippedPaths": [{"path": "assets/logo.bin", "reason": "binary"}], "maxFileBytes": 1048576},
 "code":     {"total": 7, "truncated": false, "items": [
   {"path": "src/payments/charge.rs", "matchCount": 3,
    "matches": [{"line": 42, "text": "fn charge(amount: i64) {", "before": ["…"], "after": ["…"]}]}]},
 "path":     {"total": 1, "items": [{"path": "src/payments/charge.rs"}]},
 "symbol":   {"total": 1, "items": [{"name": "charge", "kind": "function", "path": "src/payments/charge.rs", "line": 42}]},
 "docs":     {"total": 1, "items": [{"id": 3, "section": "docs", "slug": "payments", "title": "Payments", "snippet": "…", "outdated": false}]},
 "commits":  {"total": 2, "items": [{"id": "<commit>", "branch": "main", "message": "…", "createdAt": "…"}]},
 "findings": {"total": 1, "items": [{"id": 5, "title": "…", "severity": "high", "status": "open", "path": "…", "lineStart": 40}]}}
```
- Only the requested type keys are present (all six for `all`). `total` may be a lower bound when
  `truncated: true` (code search stops scanning after 1000 matching files).
- `index.pending` counts blobs awaiting indexing. `index.skipped` counts blobs classified as `binary`,
  `too_large` (the JSON count is `tooLarge`), or `error`. These are distinct blob counts after applying
  `path` and `ext` to visible paths in the resolved snapshot for code, path, symbol, and all searches.
  Other search types report coverage for the whole default-branch snapshot. The search term, symbol kind,
  and pagination do not affect coverage. `skippedPaths` lists up to 20 paths in the same scope, sorted by path,
  with their classification as `reason`. Multiple paths may point to the same skipped blob. `maxFileBytes`
  is the configured byte limit. Skipped blobs are excluded from code and symbol results. Path search still
  lists their paths. `commit` is the resolved commit ID.
- `index.skipped.generated` (Q) counts visible paths that the snapshot's `.gitattributes` marks
  `linguist-generated` (rules in `src/generated.rs`); they are excluded from code and symbol results like skipped
  blobs, listed in `skippedPaths` with reason `generated`, and still found by path search.
- Audit: one event `search` per request (details `{type, ref}` only — **never the query text**, it can
  contain secrets). MCP calls are already audited as `mcp.call`; do not add a second event for them.

## H2. Symbols

Extracted at index time by line-based regexes per extension (no tree-sitter). Keep it in one table-driven
function `symbols(ext, content) -> Vec<(name, kind, line)>`, max 2000 per file, names ≤ 255 chars:
- `rs`: `fn`, `struct`, `enum`, `trait`, `type`, `const`/`static`, `mod` (`impl` blocks are skipped)
- `ts`,`tsx`,`js`,`jsx`,`mjs`: `function`, `class`, `interface`, `type X =`, `enum`, exported `const X =`
  (arrow functions `const x = (...) =>` → `function`)
- `py`: `def` (indented → `method`), `class`
- `go`: `func` (with receiver → `method`), `type X struct|interface`
- `java`,`kt`,`cs`: `class`, `interface`, `enum`, methods (best effort)
- `php`: `function`, `class`, `interface`, `trait`; `rb`: `def`, `class`, `module`
- `c`,`h`,`cpp`,`hpp`: function definitions at column 0 (best effort), `struct`, `class`
- others: none.

`type=symbol`: match on `lower(name)`: exact match first, then prefix, then substring; filter `kind`, `path`,
`ext`; only blobs in the snapshot. Each symbol hash may appear at many paths → one item per path.

`GET /api/repositories/{key}/outline?ref=&path=` — permission **read**: symbols of one file, ordered by line:
`{"path","ref","commit","indexed": {…},"status","symbols":[{"name","kind","line"}]}`.
`indexed` has the same coverage shape as search's `index`, for this file alone. `status` is `text`,
`binary`, `too_large`, `error`, or `pending`. A missing file returns 404 `file_not_found`.

## H3. "Semantic" search = AI-driven

No server-side semantic model. H3 is delivered as:
- MCP tool descriptions + `initialize` instructions that tell the AI how to search well: search `symbol`
  and `path` first, then `code`, try synonyms/several short queries, use `outline` before `read_file`,
  read only the lines it needs.
- `read_file` gets optional `startLine`/`endLine` (1-based, inclusive; `structuredContent` adds
  `startLine`, `endLine`, `totalLines`) so the AI can read just the matched region. Existing behaviour
  without these args is unchanged. Implement on the REST side the read_file tool already uses (query
  params, ignored by raw downloads).

## H4. MCP tools

| tool | input | REST | flags |
|---|---|---|---|
| `search` | `{repo, q, type?, ref?, mode?, case?, path?, ext?, kind?, limit?, offset?, context?}` | GET /search | read-only |
| `get_file_outline` | `{repo, path, ref?}` | GET /outline | read-only |
| `read_file` (changed) | + `startLine?`, `endLine?` | as before | read-only |

Tool count becomes **28**. Descriptions must say: results are limited to what the caller can read; results
are for one ref; `index.pending > 0` means indexing is still running. Files counted in `index.skipped`
were not searched by content. Use `read_file` if needed. Update `initialize` instructions with
2–3 sentences on the search strategy above.

## Web UI

- Repo tab **"Search"** (`:repo/search?q=&type=&ref=`): search box, type tabs with counts (All, Code, Files,
  Symbols, Docs, Commits, Findings), ref selector (branches), options (regex, case, path prefix). Code results:
  path link → file view at the line (`#L42` if the blob view supports it, else just the file), snippet with
  the match highlighted. Docs/commits/findings link to their existing pages. Notice when `index.pending > 0`
  ("Indexing in progress, results may be incomplete").
- Global: pressing `/` on any repo page focuses a small search box in the repo header that opens the Search tab.
- File view: optional "Outline" side panel from `/outline` (collapsible); click → scroll to line.

## Docs

- `docs/MCP.md` is outdated (lists 11 tools, status section from phase B). Rewrite the tool table with **all
  28 tools** grouped (Repo / Findings / Docs / Rules / Tasks / Reports / Search), short "how an AI should
  search" section, and update Status (ChatGPT OAuth tested on prod 2026-12-02; claude.ai client exists,
  not tested). Keep the auth/limits/audit/curl sections, fix only what is wrong.

## Tests

- Server/contract tests: index a small repo (wait for indexer or call an internal `index_pending(pool)` once
  in tests), then: code text + regex + case, invalid regex 400, path, ext and prefix filters, ref = other
  branch shows only that branch's files, symbol exact/prefix + kind, outline, docs/commits/findings,
  `all` shape, user without read → 404/403 like other endpoints, binary and too-large files not returned,
  audit event has no query text, `read_file` line range, MCP `tools/list` has 28 tools.
- Verify deletion, rename, and changed lines against the current branch, the previous commit ID, and a
  different branch. Resume a partial backfill with a fresh app state on the same database, and verify
  rollback of a failed batch. For the same caller, compare search to tree and file reads with a read-only
  path rule and a task token with a write scope. Verify skipped counts, path samples, and outline status.

## Addendum (owner's spec, 2026-12-03) — overrides anything above that conflicts

Source: owner's technical task "Phase H — Smart Search". Semantic search is **not needed now** (H3 above stays
as the AI-driven approach, no model). No extra services (no Elasticsearch, Redis, AI model).

1. **More resource types:** `type` also accepts `pulls`, `tasks`, `releases`; `all` returns all nine.
   - `pulls`: title/description ILIKE, or `#N`/`N` matches the PR `id` (PRs have no separate number). Items
     `{"id","title","status","sourceBranch","targetBranch","createdAt"}`, newest first.
   - `tasks`: distinct `task_ref` of task tokens in this repo ILIKE (same data and permission as `GET /tasks`).
     Items `{"taskRef","branch","tokens","finished": bool,"finishStatus","lastActivityAt"}`.
     Task report pages are found by `docs` (section `reports`); docs items include `section`.
   - `releases`: `version`/`message` ILIKE. Items `{"version","versionType","message"(first line),"commitId","createdAt"}`.
   - `docs` covers all sections (`docs`, `context`, `reports`); optional `section` param filters.
2. **Exact / partial / case:** new param `exact=true` → whole-word match in code/docs/messages (word boundaries),
   equality for symbol names and file names; default partial (substring). `case` as before. User input is
   always escaped for LIKE (`%`, `_`, `\`) and for regex in text mode — the query is never interpolated into SQL.
3. **Branch filter:** new param `branch` filters `commits` (commit branch), `findings` (finding branch),
   `pulls` (source or target). Code/path/symbol use `ref` (a branch name works there).
4. **Pagination:** every type section has `{"total","offset","limit","hasMore","items"}`. Single type: `offset`
   + `limit` (1–100). `all`: first page only (`limit` per type, default 5) — the client follows up with a
   single `type`.
5. **Commit ID in results:** every `code`, `path` and `symbol` item has `"commit"` (the resolved snapshot
   commit, also at top level); commits items have `id`; findings items have `commitId`.
6. **Task tokens:** a task token can search only its own repository (other repos → the same error as other
   read endpoints). Test it.
7. **Performance & security tests** (required):
   - perf: a repo with ≥ 3000 indexed text files (~2 MB total) — code text search, regex and symbol search each
     < 500 ms on the test DB (assert with margin, mark `#[ignore]` if too slow for CI and document the measured
     numbers in this contract's "Measured" section below); confirm via `EXPLAIN` that the trgm indexes are used.
   - security: no read permission → same status as other endpoints; task token on another repo denied;
     `%`/`_`/`'`/`\` in `q` are literal (no SQL injection, no wildcard); catastrophic regex hits
     `search_timeout`, not a hung request; binary/too-large blobs never returned; audit row has no query text;
     results from other repositories never appear (two repos sharing the same blob hash).
8. **Web:** `Cmd/Ctrl+K` on any repo page opens a quick-search popup (type `all`, debounced, keyboard
   navigation, Enter on an item opens it; "See all results" → Search tab). `/` focuses it too. Filters: All,
   Code, Files, Symbols, Docs, Findings, Commits, Pull requests, Tasks, Releases. Every result opens its object
   (file at line, doc page, finding, commit, PR, task page, release).
9. **API docs:** update `contract-tests/API.md` with `/search` and `/outline` (server side), and `docs/MCP.md`
   (web side).

### Measured

2026-12-03, local PostgreSQL 15 (test container), 3000 indexed text files (~2 MB):
code text search 37 ms, code regex 32 ms, symbol search 29 ms (full HTTP request). `EXPLAIN (ANALYZE)` shows
Bitmap Index Scans on `search_blobs_content_trgm` and `search_symbols_name_trgm`. Run:
`cargo test -p fullrepo-server --test search search_benchmark -- --ignored --nocapture` from `cli/`.
Set `FULLREPO_SEARCH_BENCH_FILES` (default 3000) and `FULLREPO_SEARCH_BENCH_USERS` (default 1) to
change the dataset and concurrent client count. Each client runs 10 rounds of code text, code regex,
symbol, and path queries. The benchmark prints p50, p95, and max latency for each query type and
total requests per second. The timings above are from the original single-request benchmark.


### Verification benchmark (2026-12-03, owner's checklist)

Laptop (Apple Silicon), PostgreSQL 17 in Docker (2.5 GB VM, disk-backed), release build, each revision in its own
target dir, runs interleaved, PostgreSQL restarted before every run. Warm = 10 rounds per user; error rate 0 in every run.
Noise on this machine is high (the same binary varied up to 2x between runs), so read differences < 2x with care.

Warm latency p95 (ms) and throughput, before → after the snapshot cache (`6b75565`):

| files / users | code text | regex | symbol | path | all | req/s |
|---|---|---|---|---|---|---|
| 10k / 5  | 127 → 16 | 118 → 13 | 141 → 9 | 92 → 10 | 184 → 18 | 50 → 571 |
| 10k / 10 | 341 → 27 | 357 → 20 | 489 → 18 | 307 → 15 | 404 → 27 | 39 → 650 |
| 50k / 5  | 1918 → 36 | 1078 → 32 | 1211 → 28 | 717 → 41 | 1935 → 61 | 6 → 226 |
| 50k / 10 | 3673 → 30 | 3049 → 42 | 3205 → 42 | 2097 → 38 | 4663 → 54 | 4 → 418 |
| own source tree (≈1 600 files) / 5 | 124 → 74 | 55 → 64 | 30 → 46 | 27 → 23 | 87 → 111 | 133 → 152 |

Cold (first request on a fresh commit), 50k files: before 186–628 ms, after 153–232 ms.
Mixed load (10 searching users + 20 pushes × 200 files + background indexer), 50k files: search p95 2.9–4.9 s → 1.3–1.6 s,
push p50 5.4 s → 2.9 s, index drained 1.3–2.1 s after the last push. Search process RSS peak 261 → 173 MiB;
PostgreSQL temp spill 1.8 GB → 0; pool peak 8 connections.

Disk footprint (search tables + all trigram indexes):

| data | raw text | index total | ratio | biggest part |
|---|---|---|---|---|
| own source tree | 3.5 MB | 10.2 MB | 2.95x | content trigram GIN 5.8 MB |
| 10k synthetic files | 5.9 MB | 28.1 MB | 4.73x | content trigram GIN 9.9 MB, symbol name GIN 5.6 MB |
| 50k synthetic files | 29.9 MB | 94.3 MB | 3.16x | content trigram GIN 22.4 MB |

Duplication: a branch with 1% changed files adds only those blobs (500 rows, 0.5 MB at 50k); a second repository with
the same files duplicates the index (50k rows, 61.7 MB), like the per-repository blob storage itself. Kept as is.

Footprint reduction attempt (`1a11678`, migration 0013: lz4 + `toast_tuple_target`, per-language symbol extraction):
own source tree 10.2 → 9.7 MB (−5%, all from fewer symbol rows); synthetic unchanged; the lz4/inline setting made the
content table larger (1.5 → 1.8 MB). Not merged: the gain does not justify a new push-path dependency (owner's rule:
no complexity without measured need). Migration number 0013 stays unused.

## Snapshot cache memory limits (owner, 2026-12-03) — last H item

Owner accepted the disk ratio (~2.95x on real code); **do not touch the index structure or anything else**. Only the
commit snapshot cache in `src/search.rs` changes: from "16 entries, no byte limit" to a **weighted LRU**.

- Config (`fullrepo.search.snapshot-cache.*`, env overrides like the other search keys):
  `max-entries` (default 16), `max-bytes` (default 128 MiB), `max-concurrent-builds` (default 4).
  `max-entries = 0` or `max-bytes = 0` disables caching (every search builds its snapshot, still single-flight-free).
- **Weight** = estimated bytes of a `CachedSnapshot`, computed once when it is built: sum over files of path bytes +
  hash bytes + a fixed per-entry overhead for the two maps and the `Arc`s (derive the constant from the struct layout,
  document it next to the code; a test asserts the estimate is within a sane band of a measured value is not required —
  keep it simple and conservative). Coverage data added later is small; add its weight when it is set.
- **Admission:** a snapshot whose weight > `max-bytes` is never kept in the cache; the request (and the requests waiting
  on the same single-flight slot) still get it and the search works. The slot is removed after the build.
- **Eviction:** after each insert, evict least-recently-used entries until `entries <= max-entries` and
  `cached bytes <= max-bytes`.
- **Memory held outside the cache counts:** keep a process-wide `live bytes` gauge = bytes of every `CachedSnapshot`
  alive (cached, evicted but still held by an active request, oversize, being returned). Increment on creation,
  decrement on `Drop`. Eviction uses the budget `max-bytes` against **cached bytes + uncached live bytes**, i.e. when
  active requests hold large uncached snapshots, the cache shrinks to make room (it never evicts something it cannot
  free — evicting only drops the cache's reference).
- **Parallel builds:** a semaphore with `max-concurrent-builds` permits around building a snapshot (loading + parsing the
  commit files). Extra builds wait (cancellation-safe; the request's normal timeouts still apply). This bounds the
  transient memory of concurrent builds; document that the byte limit is for the cache + live snapshots, not a hard
  limit for the whole process.
- **Keep:** single-flight (one build per (repository, commit) at a time, waiters share the result), key
  `(repository_id, commit_id)`, permission checks on every request (nothing about authorization is cached).
- **Metrics:** counters `hits`, `misses`, `evictions`, `oversize_rejections`, `builds_waiting` (gauge), gauges
  `entries`, `cached_bytes`, `live_bytes`, plus the config limits. Expose them via
  `GET /api/admin/search/snapshot-cache` — system admins only (`is_admin`), 403 otherwise; also log one `info` line
  per eviction batch / oversize rejection (no paths, no repo names — ids only).
- **Tests:** unit tests for the LRU (count limit, byte limit, oversize rejection, uncached live bytes shrinking the
  cache, metrics); a concurrency test (many parallel searches on several commits with tiny limits: no deadlock, results
  identical to an uncached run, `live_bytes` returns to the cached total when requests end, semaphore bound respected);
  the existing search DB tests stay green; the ignored benchmark gets the cache metrics in its report, and a performance
  regression run at 10k and 50k files must stay in the same range as the "after" numbers above.

### Snapshot cache — measured (2026-12-03)

Implemented as specified; estimate = path + hash bytes + 240 bytes per file (conservative: with 32 cached 50k-file
snapshots the estimate was 494 MiB while the whole process peaked at 393 MiB RSS). Same setup as the verification
benchmark (separate target dir, disk-backed PostgreSQL restarted before each run). Errors: 0 in every run.

Regression (warm, 10 users): 10k files p95 17–27 ms, 671 req/s (before this change 15–27 ms, 650 req/s);
50k files p95 20–37 ms, 521 req/s (before 30–54 ms, 418 req/s). No regression.

Worst case — 50k files, 32 distinct commits, 16 users querying random commits (working set ≈ 32 × 15.5 MiB estimated):

| cache limits | RSS peak / avg | cached (est.) | hits / misses | evictions | p95 | req/s |
|---|---|---|---|---|---|---|
| disabled | 312 / 228 MiB | 0 | 0 / 480 | 0 | 1.6–1.8 s | 13.3 |
| default 16 / 128 MiB | 326 / 266 MiB | 123.6 MiB, 8 entries | 156 / 324 | 316 | ~1.5 s | 15.6 |
| 64 / 1 GiB | 393 / 314 MiB | 494 MiB, 32 entries | 448 / 32 | 0 | 0.5–1.2 s | 114.7 |

With default limits the cache stayed within 128 MiB (bytes limit binding at 8 of 16 entries) and live bytes never
exceeded the cached bytes; builds_waiting peaked at 1–2 (semaphore 4). When the working set exceeds the limit, latency
falls back to the uncached level instead of RAM growing. Most of the remaining RSS without cache comes from transient
per-request snapshot builds, bounded by `max-concurrent-builds`. Operators with large multi-commit workloads can raise
`FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_BYTES` (see deploy/README.md).
