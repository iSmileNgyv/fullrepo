# Graph server resources and incremental indexing (M5 section 3)

Date 2026-12-04; release build; Postgres 17 (disk-backed container); default server config (search/graph interval 2000 ms, so index/graph times have about 2 s resolution).

## Import (one commit per project)

| project | files | source MB | push ms | index done s | graph ready s | graph build ms | RSS peak MB | RSS steady MB | graph json MB (zstd MB) | edges |
|---|---|---|---|---|---|---|---|---|---|---|
| flask | 83 | 1.4 | 758 | 3.79 | 4.28 | 70 | 45.7 | 8.4 | 0.66 (0.08) | 875 |
| ripgrep | 105 | 3.4 | 222 | 1.81 | 3.66 | 436 | 40.6 | 12.4 | 0.93 (0.11) | 2227 |
| cpython | 1976 | 85.1 | 3372 | 73.31 | 76.82 | 1239 | 223.9 | 7.8 | 26.23 (2.97) | 17960 |

## Database growth per project (pg_total_relation_size delta, bytes)

| project | search_blobs | search_symbols | graph_facts | graph_snapshots | blobs+commits | database |
|---|---|---|---|---|---|---|
| flask | 3,776,512 | 1,130,496 | 180,224 | 212,992 | 221,184 | 5,545,984 |
| ripgrep | 1,884,160 | 704,512 | 262,144 | 106,496 | 106,496 | 3,063,808 |
| cpython | 44,007,424 | 17,047,552 | 4,071,424 | 20,086,784 | 2,400,256 | 87,785,472 |

## Query latency (warm, 200 requests, sequential, ms p50 / p95)

| project | map | file | symbol | impact (paths) | impact (symbol) | search code | search symbol |
|---|---|---|---|---|---|---|---|
| flask | 5.5 / 6.59 | 5.51 / 7.53 | 5.74 / 8.55 | 3.64 / 5.16 | 5.35 / 7.96 | 24.99 / 52.78 | 6.79 / 15.31 |
| ripgrep | 4.27 / 6.65 | 6.05 / 10.77 | 4.88 / 12.01 | 5.11 / 10.58 | 4.32 / 5.42 | 44.39 / 119.78 | 25.73 / 70.56 |
| cpython | 164.35 / 231.91 | 126.13 / 192.73 | 108.31 / 177.43 | 100.11 / 118.03 | 102.12 / 121.99 | 60.42 / 656.01 | 7.84 / 32.82 |

## Graph cache metrics after each project

- flask: `{"hits": 6, "misses": 1, "evictions": 0, "oversize_rejections": 0, "entries": 1, "cached_bytes": 2075465, "live_bytes": 2075465, "max_entries": 8, "max_bytes": 67108864}`
- ripgrep: `{"hits": 1160, "misses": 2, "evictions": 0, "oversize_rejections": 0, "entries": 2, "cached_bytes": 5084521, "live_bytes": 5084521, "max_entries": 8, "max_bytes": 67108864}`
- cpython: `{"hits": 2346, "misses": 20, "evictions": 2, "oversize_rejections": 12, "entries": 0, "cached_bytes": 0, "live_bytes": 0, "max_entries": 8, "max_bytes": 67108864}`

## Incremental replay (ripgrep-hist_replay, last 3 commits)

Base 8d872ae0a1 pushed first (full build 118 ms); then 3 commits, 2 built incrementally.
Push latency p50 87 ms, max 89 ms. Graph build p50 10.0 ms, max 18 ms. Relinked p50 2.0, max 6 of 72 files. RSS during replay {'peak_mb': 382.3, 'median_mb': 105.6}. Steps whose stored graph has a base (built_from set): {'n': 2, 'graph_ms_p50': 9.0, 'graph_ms_max': 10, 'relinked_p50': 1.5, 'relinked_max': 2}.

| # | git | changed files | push ms | graph build ms | relinked | facts extracted | built from | graph ready s |
|---|---|---|---|---|---|---|---|---|
| 1 | e257f61f | 2 | 89 | 10 | 2 | 1 | incremental | 2.14 |
| 2 | 45873cbe | 3 | 87 | 18 | 6 | 2 | full | 3.59 |
| 3 | 74fd3afe | 2 | 78 | 8 | 1 | 1 | incremental | 2.13 |

## Incremental replay (ripgrep-hist-g6_replay, last 3 commits)

Base 8d872ae0a1 pushed first (full build 160 ms); then 3 commits, 3 built incrementally.
Push latency p50 87 ms, max 87 ms. Graph build p50 17.0 ms, max 25 ms. Relinked p50 2.0, max 6 of 72 files. RSS during replay {'peak_mb': 32.6, 'median_mb': 24.9}. Steps whose stored graph has a base (built_from set): {'n': 3, 'graph_ms_p50': 17.0, 'graph_ms_max': 25, 'relinked_p50': 2.0, 'relinked_max': 6}.

| # | git | changed files | push ms | graph build ms | relinked | facts extracted | built from | graph ready s |
|---|---|---|---|---|---|---|---|---|
| 1 | e257f61f | 2 | 87 | 25 | 2 | 1 | incremental | 5.97 |
| 2 | 45873cbe | 3 | 87 | 13 | 6 | 2 | incremental | 5.84 |
| 3 | 74fd3afe | 2 | 81 | 17 | 1 | 1 | incremental | 5.87 |

## Incremental == full (default_config)

Final commit 757210173fce6ddd15e31db8b1c6798f1e8c13c2f1fe1075f657be37d1348e4d. Natural built_from `c09f107304ea799aa1fc2007ff3a6510a725d99ba671f40d610e7861b79e6658`. Incremental built from `c09f107304ea799aa1fc2007ff3a6510a725d99ba671f40d610e7861b79e6658`; scratch rebuild (no ancestor snapshot, facts deleted, server restarted) built from `None`.
Decompressed JSON: incremental 180,959 bytes, full 180,959 bytes. **Identical: True**.
sha256 incremental `80dc980c44564b0ac6cc8e77750dc0a03c7425449c08c09a2862b95fab51bfe0`, full `80dc980c44564b0ac6cc8e77750dc0a03c7425449c08c09a2862b95fab51bfe0`.

## Incremental == full (graph_interval_6s)

Final commit 89642e334eb6a177eaf5a5bfb0445f1da734d2f09edbac09073f3151a51851b8. Natural built_from `c0a3f1b39576c780f8616239b5b6a3dc0a5ed2df4358ba45d1208a89474e254d`. Incremental built from `c0a3f1b39576c780f8616239b5b6a3dc0a5ed2df4358ba45d1208a89474e254d`; scratch rebuild (no ancestor snapshot, facts deleted, server restarted) built from `None`.
Decompressed JSON: incremental 180,959 bytes, full 180,959 bytes. **Identical: True**.
sha256 incremental `fe37529665387c3eb5f4c1041676fe92a734ce1f203e65ede50cc46c32b6ac73`, full `fe37529665387c3eb5f4c1041676fe92a734ce1f203e65ede50cc46c32b6ac73`.

## Method notes and limitations

- Index time = until `search` reports `index.pending == 0`; graph ready = the snapshot row exists (polled in the database every 250 ms, so polling never triggers a build). Times are measured from the start of `fullrepo push`.
- RSS = `ps -o rss` of the server pid every 200 ms. Peak = max between push start and graph ready; steady = median over 10 s after 5 s idle.
- DB size per project = delta of `pg_total_relation_size` over the whole import (includes indexes and TOAST; gin pending lists may add noise). Tables are shared by all projects.
- Latency client is a single keep-alive connection, sequential, 10 warm-up requests, loopback; files/symbols sampled with a fixed seed from the project.
- Replay: base = tree of commit HEAD~N (first-parent chain) pushed as a full build, then N commits; each tree exported with `git archive` and filtered by the same exclusions as the import (so changed files counts are after filtering).
- `built_from = null` after a replay push means the stored graph was a full-relink build: when the default-branch graph builder (2 s poll) runs before the search index of the push is complete it stores a partial graph, and the completion rebuild starts from that partial graph of the same commit, so no ancestor is used. The `graph_interval_6s` replay avoids that race.
- Incremental == full: scratch rebuild after deleting every snapshot and graph facts of the repository and restarting the server (in-memory cache empty); compared decompressed zstd JSON bytes.
