# Graph server resources and incremental indexing (M5 section 3)

Date 2026-12-03; release build; Postgres 17 (disk-backed container); default server config (search/graph interval 2000 ms, so index/graph times have about 2 s resolution).

## Import (one commit per project)

| project | files | source MB | push ms | index done s | graph ready s | graph build ms | RSS peak MB | RSS steady MB | graph json MB (zstd MB) | edges |
|---|---|---|---|---|---|---|---|---|---|---|
| php | 2295 | 15.0 | 1257 | 9.57 | 12.58 | 2730 | 116.6 | 12.5 | 15.10 (0.94) | 20383 |
| ts-aihubweb | 233 | 2.6 | 546 | 2.12 | 2.56 | 125 | 55.0 | 31.1 | 0.87 (0.10) | 2158 |
| csharp-aihub | 788 | 7.3 | 847 | 4.38 | 6.1 | 596 | 95.0 | 35.0 | 4.49 (0.40) | 5906 |
| rust-ripgrep | 105 | 3.4 | 537 | 2.49 | 3.28 | 297 | 45.1 | 33.1 | 0.80 (0.10) | 1046 |
| python-flask | 83 | 1.4 | 539 | 3.36 | 3.42 | 111 | 34.5 | 21.4 | 0.65 (0.08) | 556 |
| rust-fullrepo-cli | 181 | 2.6 | 668 | 3.16 | 4.72 | 320 | 47.6 | 24.5 | 1.42 (0.15) | 3158 |

## Database growth per project (pg_total_relation_size delta, bytes)

| project | search_blobs | search_symbols | graph_facts | graph_snapshots | blobs+commits | database |
|---|---|---|---|---|---|---|
| php | 16,957,440 | 6,635,520 | 2,326,528 | 1,974,272 | 1,327,104 | 29,442,048 |
| ts-aihubweb | 3,121,152 | 294,912 | 180,224 | 0 | 106,496 | 3,702,784 |
| csharp-aihub | 5,382,144 | 720,896 | 843,776 | 8,192 | 442,368 | 7,397,376 |
| rust-ripgrep | 1,097,728 | 352,256 | 221,184 | 0 | 90,112 | 1,785,856 |
| python-flask | 1,359,872 | 204,800 | 98,304 | 0 | 106,496 | 1,777,664 |
| rust-fullrepo-cli | 1,556,480 | 319,488 | 434,176 | 0 | 294,912 | 2,613,248 |

## Query latency (warm, 200 requests, sequential, ms p50 / p95)

| project | map | file | symbol | impact (paths) | impact (symbol) | search code | search symbol |
|---|---|---|---|---|---|---|---|
| php | 11.25 / 12.48 | 4.23 / 5.71 | 4.0 / 5.44 | 4.0 / 4.84 | 4.51 / 5.7 | 17.26 / 236.56 | 5.47 / 62.95 |
| ts-aihubweb | 3.58 / 4.93 | 3.54 / 4.22 | 3.46 / 4.26 | 3.46 / 4.26 | 3.52 / 5.27 | 34.89 / 41.81 | 6.97 / 11.52 |
| csharp-aihub | 5.94 / 6.63 | 3.66 / 4.23 | 3.57 / 4.2 | 3.65 / 4.73 | 3.76 / 5.46 | 76.81 / 87.21 | 10.23 / 17.08 |
| rust-ripgrep | 3.23 / 3.69 | 3.55 / 4.18 | 3.46 / 4.56 | 3.53 / 4.21 | 3.42 / 4.35 | 36.88 / 44.82 | 6.86 / 16.36 |
| python-flask | 3.37 / 4.0 | 3.49 / 3.93 | 3.46 / 3.96 | 3.57 / 4.37 | 3.49 / 4.75 | 21.31 / 26.16 | 6.02 / 9.35 |
| rust-fullrepo-cli | 3.92 / 5.33 | 3.63 / 5.15 | 3.54 / 5.12 | 3.5 / 4.63 | 3.58 / 4.51 | 33.36 / 39.7 | 7.83 / 16.42 |

## Graph cache metrics after each project

- php: `{"hits": 7, "misses": 2, "evictions": 0, "oversize_rejections": 0, "entries": 1, "cached_bytes": 47258201, "live_bytes": 47258201, "max_entries": 8, "max_bytes": 67108864}`
- ts-aihubweb: `{"hits": 1160, "misses": 3, "evictions": 0, "oversize_rejections": 0, "entries": 2, "cached_bytes": 50077852, "live_bytes": 50077852, "max_entries": 8, "max_bytes": 67108864}`
- csharp-aihub: `{"hits": 2316, "misses": 4, "evictions": 1, "oversize_rejections": 0, "entries": 2, "cached_bytes": 16852120, "live_bytes": 16852120, "max_entries": 8, "max_bytes": 67108864}`
- rust-ripgrep: `{"hits": 3470, "misses": 5, "evictions": 1, "oversize_rejections": 0, "entries": 3, "cached_bytes": 19360257, "live_bytes": 19360257, "max_entries": 8, "max_bytes": 67108864}`
- python-flask: `{"hits": 4624, "misses": 6, "evictions": 1, "oversize_rejections": 0, "entries": 4, "cached_bytes": 21355418, "live_bytes": 21355418, "max_entries": 8, "max_bytes": 67108864}`
- rust-fullrepo-cli: `{"hits": 5778, "misses": 7, "evictions": 1, "oversize_rejections": 0, "entries": 5, "cached_bytes": 25928431, "live_bytes": 25928431, "max_entries": 8, "max_bytes": 67108864}`

## Incremental replay (php-hist_replay, last 30 commits)

Base 1098c1c2ab pushed first (full build 728 ms); then 30 commits, 8 built incrementally.
Push latency p50 522 ms, max 691 ms. Graph build p50 695.5 ms, max 881 ms. Relinked p50 2082.0, max 2185 of 2295 files. RSS during replay {'peak_mb': 199.5, 'median_mb': 130.8}. Steps whose stored graph has a base (built_from set): {'n': 8, 'graph_ms_p50': 695.5, 'graph_ms_max': 848, 'relinked_p50': 2101.5, 'relinked_max': 2185}.

| # | git | changed files | push ms | graph build ms | relinked | facts extracted | built from | graph ready s |
|---|---|---|---|---|---|---|---|---|
| 1 | 328d9c37 | 7 | 556 | 506 | 1755 | 6 | full | 1.95 |
| 2 | c6d69e2b | 37 | 495 | 607 | 1779 | 31 | full | 4.8 |
| 3 | d39f3955 | 2 | 497 | 17 | 0 | 0 | incremental | 1.27 |
| 4 | dc142974 | 75 | 498 | 649 | 1812 | 69 | full | 4.39 |
| 5 | c4a87fea | 33 | 521 | 587 | 1807 | 31 | incremental | 3.64 |
| 6 | 7afb53e8 | 44 | 510 | 574 | 1823 | 28 | full | 2.27 |
| 7 | f5a68975 | 162 | 577 | 848 | 1919 | 154 | full | 4.79 |
| 8 | a947b9b1 | 25 | 524 | 631 | 1908 | 18 | full | 2.34 |
| 9 | 817b72da | 39 | 691 | 661 | 1917 | 21 | full | 4.82 |
| 10 | ad6af256 | 47 | 522 | 687 | 1934 | 37 | full | 4.35 |
| 11 | 773dac84 | 75 | 550 | 735 | 1984 | 73 | full | 2.75 |
| 12 | 2d39aae7 | 103 | 529 | 815 | 2044 | 96 | full | 4.71 |
| 13 | d5997131 | 73 | 561 | 881 | 2070 | 67 | full | 4.83 |
| 14 | 65a0c32e | 41 | 522 | 727 | 2086 | 35 | incremental | 3.81 |
| 15 | 7f65ff81 | 28 | 529 | 740 | 2093 | 27 | full | 4.44 |
| 16 | 7fb7f9bf | 20 | 514 | 674 | 2084 | 18 | full | 2.62 |
| 17 | 31168574 | 54 | 519 | 765 | 2119 | 46 | full | 4.76 |
| 18 | c20b7f15 | 1 | 534 | 660 | 2075 | 1 | full | 4.76 |
| 19 | 1e36b31d | 14 | 511 | 691 | 2080 | 14 | incremental | 3.5 |
| 20 | c8c0d718 | 74 | 555 | 779 | 2130 | 61 | full | 4.69 |
| 21 | bfabc901 | 48 | 499 | 811 | 2127 | 39 | full | 4.8 |
| 22 | 5532efcf | 13 | 506 | 706 | 2122 | 13 | full | 4.94 |
| 23 | 058d5041 | 34 | 515 | 775 | 2141 | 34 | incremental | 3.82 |
| 24 | fdc272a8 | 10 | 501 | 695 | 2139 | 6 | full | 4.69 |
| 25 | ad60ac56 | 1 | 498 | 688 | 2116 | 1 | full | 4.52 |
| 26 | d962f6c7 | 8 | 532 | 655 | 2124 | 8 | incremental | 1.65 |
| 27 | e78d5a9f | 15 | 490 | 696 | 2129 | 15 | full | 4.67 |
| 28 | 19e8f2a3 | 57 | 543 | 812 | 2153 | 38 | full | 4.96 |
| 29 | e658b3d3 | 3 | 514 | 700 | 2117 | 3 | incremental | 3.86 |
| 30 | 0b671912 | 64 | 543 | 848 | 2185 | 52 | incremental | 3.82 |

## Incremental replay (php-hist-g6_replay, last 30 commits)

Base 1098c1c2ab pushed first (full build 986 ms); then 30 commits, 30 built incrementally.
Push latency p50 530 ms, max 661 ms. Graph build p50 689.5 ms, max 1083 ms. Relinked p50 2078.5, max 2185 of 2295 files. RSS during replay {'peak_mb': 176.4, 'median_mb': 118.6}. Steps whose stored graph has a base (built_from set): {'n': 30, 'graph_ms_p50': 689.5, 'graph_ms_max': 1083, 'relinked_p50': 2078.5, 'relinked_max': 2185}.

| # | git | changed files | push ms | graph build ms | relinked | facts extracted | built from | graph ready s |
|---|---|---|---|---|---|---|---|---|
| 1 | 328d9c37 | 7 | 552 | 548 | 1755 | 6 | incremental | 5.29 |
| 2 | c6d69e2b | 37 | 661 | 601 | 1779 | 31 | incremental | 5.77 |
| 3 | d39f3955 | 2 | 508 | 24 | 0 | 0 | incremental | 5.23 |
| 4 | dc142974 | 75 | 558 | 652 | 1812 | 69 | incremental | 5.97 |
| 5 | c4a87fea | 33 | 533 | 588 | 1807 | 31 | incremental | 5.74 |
| 6 | 7afb53e8 | 44 | 484 | 582 | 1823 | 28 | incremental | 6.08 |
| 7 | f5a68975 | 162 | 560 | 1083 | 1919 | 154 | incremental | 6.33 |
| 8 | a947b9b1 | 25 | 533 | 648 | 1898 | 18 | incremental | 5.58 |
| 9 | 817b72da | 39 | 501 | 637 | 1917 | 21 | incremental | 5.83 |
| 10 | ad6af256 | 47 | 520 | 663 | 1932 | 37 | incremental | 6.12 |
| 11 | 773dac84 | 75 | 550 | 755 | 1984 | 73 | incremental | 5.9 |
| 12 | 2d39aae7 | 103 | 556 | 841 | 2037 | 96 | incremental | 5.94 |
| 13 | d5997131 | 73 | 569 | 758 | 2070 | 67 | incremental | 5.77 |
| 14 | 65a0c32e | 41 | 538 | 724 | 2086 | 35 | incremental | 6.01 |
| 15 | 7f65ff81 | 28 | 530 | 690 | 2093 | 27 | incremental | 5.56 |
| 16 | 7fb7f9bf | 20 | 524 | 689 | 2077 | 18 | incremental | 5.79 |
| 17 | 31168574 | 54 | 531 | 764 | 2118 | 46 | incremental | 5.94 |
| 18 | c20b7f15 | 1 | 481 | 635 | 2075 | 1 | incremental | 5.92 |
| 19 | 1e36b31d | 14 | 505 | 680 | 2080 | 14 | incremental | 5.79 |
| 20 | c8c0d718 | 74 | 541 | 754 | 2126 | 61 | incremental | 5.78 |
| 21 | bfabc901 | 48 | 518 | 723 | 2128 | 39 | incremental | 6.03 |
| 22 | 5532efcf | 13 | 505 | 684 | 2121 | 13 | incremental | 5.79 |
| 23 | 058d5041 | 34 | 524 | 740 | 2141 | 34 | incremental | 5.64 |
| 24 | fdc272a8 | 10 | 555 | 694 | 2139 | 6 | incremental | 6.07 |
| 25 | ad60ac56 | 1 | 494 | 664 | 2116 | 1 | incremental | 5.77 |
| 26 | d962f6c7 | 8 | 523 | 704 | 2124 | 8 | incremental | 5.97 |
| 27 | e78d5a9f | 15 | 521 | 695 | 2129 | 15 | incremental | 5.53 |
| 28 | 19e8f2a3 | 57 | 639 | 786 | 2153 | 38 | incremental | 5.91 |
| 29 | e658b3d3 | 3 | 503 | 664 | 2117 | 3 | incremental | 5.94 |
| 30 | 0b671912 | 64 | 547 | 787 | 2185 | 52 | incremental | 5.81 |

## Incremental == full (default_config)

Final commit 9726a2f7ec4446808ee60da9b6f0c69054b7a87b658cd21848ef21c63364d62b. Natural built_from `cb54e278d18481bb2785a6e69d8eb189cac549c2f149f1daaa9cfce0281b7422`. Incremental built from `cb54e278d18481bb2785a6e69d8eb189cac549c2f149f1daaa9cfce0281b7422`; scratch rebuild (no ancestor snapshot, facts deleted, server restarted) built from `None`.
Decompressed JSON: incremental 15,099,665 bytes, full 15,100,387 bytes. **Identical: False**.
sha256 incremental `ccbe1d16043e623e573fa3b82ea5291bcae7f66514e5aff898b077ba5b44533a`, full `fcef0b30ae2528306fd399c62b3db3925503fdcf0682581245441761a82fc70f`.

First difference:
```
{
  "first_differing_byte": 9804204,
  "file_order_equal": true,
  "only_in_incremental": [],
  "only_in_full": [],
  "first_differing_file": "docker/agent-gateway/checks.test.cjs",
  "differing_fields": [
    "links"
  ],
  "incremental_entry": "{\"hash\": \"d3ab2cbbc761d4e5819b09f11f8ece8239aec73f3a202846fd1d5add0ced29e7\", \"lang\": \"js\", \"imports\": [{\"spec\": \"node:test\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"test\"}], \"line\": 3}, {\"spec\": \"node:assert/strict\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"assert\"}], \"line\": 4}, {\"spec\": \"./checks.cjs\", \"kind\": \"module\", \"line\": 5}, {\"spec\": \"./poller.cjs\", \"kind\": \"module\", \"line\": 6}], \"links\": {\"imports\": [{\"status\": \"external\"}, {\"status\": \"external\"}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/checks.cjs\"]}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/poller.cjs\"]}], \"edges\": [{\"line\": 5, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"confidence\": \"exact\"}, {\"line\": 6, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"confidence\": \"exact\"}, {\"line\": 17, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 5, \"confidence\": \"candidate\"}, {\"line\": 40, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 57, \"kind\": \"type\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 79, \"kind\": \"call\", \"to_path\": \"docker/egress-proxy/proxy.cjs\", \"to_symbol\": 6, \"confidence\": \"candidate\"}], \"deps_paths\": [\"Cargo.toml\", \"docker/Cargo.toml\", \"docker/agent-gateway/Cargo.toml\", \"docker/agent-gateway/checks.cjs\", \"docker/agent-gateway/composer.json\", \"docker/agent-gateway/jsconfig.json\",",
  "full_entry": "{\"hash\": \"d3ab2cbbc761d4e5819b09f11f8ece8239aec73f3a202846fd1d5add0ced29e7\", \"lang\": \"js\", \"imports\": [{\"spec\": \"node:test\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"test\"}], \"line\": 3}, {\"spec\": \"node:assert/strict\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"assert\"}], \"line\": 4}, {\"spec\": \"./checks.cjs\", \"kind\": \"module\", \"line\": 5}, {\"spec\": \"./poller.cjs\", \"kind\": \"module\", \"line\": 6}], \"links\": {\"imports\": [{\"status\": \"external\"}, {\"status\": \"external\"}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/checks.cjs\"]}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/poller.cjs\"]}], \"edges\": [{\"line\": 5, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"confidence\": \"exact\"}, {\"line\": 6, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"confidence\": \"exact\"}, {\"line\": 17, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 5, \"confidence\": \"candidate\"}, {\"line\": 40, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 57, \"kind\": \"type\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 79, \"kind\": \"call\", \"to_path\": \"docker/egress-proxy/proxy.cjs\", \"to_symbol\": 6, \"confidence\": \"candidate\"}], \"deps_paths\": [\"Cargo.toml\", \"docker/Cargo.toml\", \"docker/agent-gateway/Cargo.toml\", \"docker/agent-gateway/checks.cjs\", \"docker/agent-gateway/composer.json\", \"docker/agent-gateway/jsconfig.json\","
}
```

## Incremental == full (graph_interval_6s)

Final commit bf593c2d86e995ef364aa1ce21ea38a736135a182831135b47105ee106f3b87e. Natural built_from `d7f4176f26fa6b797efd7b2e3f296d8730b2cfc7d47db6c17415f6b48f8bd541`. Incremental built from `d7f4176f26fa6b797efd7b2e3f296d8730b2cfc7d47db6c17415f6b48f8bd541`; scratch rebuild (no ancestor snapshot, facts deleted, server restarted) built from `None`.
Decompressed JSON: incremental 15,099,665 bytes, full 15,100,387 bytes. **Identical: False**.
sha256 incremental `fcb0f0f3cf15ea95649038c7090e0600c12fa97eb68b853bcaa8fa17f50c4eb0`, full `89b1c60beff9f3cb4c055364e35a667fd83307d947f7efde22c8962f7b57eb7b`.

First difference:
```
{
  "first_differing_byte": 9804204,
  "file_order_equal": true,
  "only_in_incremental": [],
  "only_in_full": [],
  "first_differing_file": "docker/agent-gateway/checks.test.cjs",
  "differing_fields": [
    "links"
  ],
  "incremental_entry": "{\"hash\": \"d3ab2cbbc761d4e5819b09f11f8ece8239aec73f3a202846fd1d5add0ced29e7\", \"lang\": \"js\", \"imports\": [{\"spec\": \"node:test\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"test\"}], \"line\": 3}, {\"spec\": \"node:assert/strict\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"assert\"}], \"line\": 4}, {\"spec\": \"./checks.cjs\", \"kind\": \"module\", \"line\": 5}, {\"spec\": \"./poller.cjs\", \"kind\": \"module\", \"line\": 6}], \"links\": {\"imports\": [{\"status\": \"external\"}, {\"status\": \"external\"}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/checks.cjs\"]}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/poller.cjs\"]}], \"edges\": [{\"line\": 5, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"confidence\": \"exact\"}, {\"line\": 6, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"confidence\": \"exact\"}, {\"line\": 17, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 5, \"confidence\": \"candidate\"}, {\"line\": 40, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 57, \"kind\": \"type\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 79, \"kind\": \"call\", \"to_path\": \"docker/egress-proxy/proxy.cjs\", \"to_symbol\": 6, \"confidence\": \"candidate\"}], \"deps_paths\": [\"Cargo.toml\", \"docker/Cargo.toml\", \"docker/agent-gateway/Cargo.toml\", \"docker/agent-gateway/checks.cjs\", \"docker/agent-gateway/composer.json\", \"docker/agent-gateway/jsconfig.json\",",
  "full_entry": "{\"hash\": \"d3ab2cbbc761d4e5819b09f11f8ece8239aec73f3a202846fd1d5add0ced29e7\", \"lang\": \"js\", \"imports\": [{\"spec\": \"node:test\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"test\"}], \"line\": 3}, {\"spec\": \"node:assert/strict\", \"kind\": \"module\", \"names\": [{\"name\": \"*\", \"alias\": \"assert\"}], \"line\": 4}, {\"spec\": \"./checks.cjs\", \"kind\": \"module\", \"line\": 5}, {\"spec\": \"./poller.cjs\", \"kind\": \"module\", \"line\": 6}], \"links\": {\"imports\": [{\"status\": \"external\"}, {\"status\": \"external\"}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/checks.cjs\"]}, {\"status\": \"exact\", \"paths\": [\"docker/agent-gateway/poller.cjs\"]}], \"edges\": [{\"line\": 5, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"confidence\": \"exact\"}, {\"line\": 6, \"kind\": \"import\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"confidence\": \"exact\"}, {\"line\": 17, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 5, \"confidence\": \"candidate\"}, {\"line\": 40, \"kind\": \"call\", \"to_path\": \"docker/agent-gateway/checks.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 57, \"kind\": \"type\", \"to_path\": \"docker/agent-gateway/poller.cjs\", \"to_symbol\": 3, \"confidence\": \"candidate\"}, {\"line\": 79, \"kind\": \"call\", \"to_path\": \"docker/egress-proxy/proxy.cjs\", \"to_symbol\": 6, \"confidence\": \"candidate\"}], \"deps_paths\": [\"Cargo.toml\", \"docker/Cargo.toml\", \"docker/agent-gateway/Cargo.toml\", \"docker/agent-gateway/checks.cjs\", \"docker/agent-gateway/composer.json\", \"docker/agent-gateway/jsconfig.json\","
}
```

## Method notes and limitations

- Index time = until `search` reports `index.pending == 0`; graph ready = the snapshot row exists (polled in the database every 250 ms, so polling never triggers a build). Times are measured from the start of `fullrepo push`.
- RSS = `ps -o rss` of the server pid every 200 ms. Peak = max between push start and graph ready; steady = median over 10 s after 5 s idle.
- DB size per project = delta of `pg_total_relation_size` over the whole import (includes indexes and TOAST; gin pending lists may add noise). Tables are shared by all projects.
- Latency client is a single keep-alive connection, sequential, 10 warm-up requests, loopback; files/symbols sampled with a fixed seed from the project.
- Replay: base = tree of commit HEAD~N (first-parent chain) pushed as a full build, then N commits; each tree exported with `git archive` and filtered by the same exclusions as the import (so changed files counts are after filtering).
- `built_from = null` after a replay push means the stored graph was a full-relink build: when the default-branch graph builder (2 s poll) runs before the search index of the push is complete it stores a partial graph, and the completion rebuild starts from that partial graph of the same commit, so no ancestor is used. The `graph_interval_6s` replay avoids that race.
- Incremental == full: scratch rebuild after deleting every snapshot and graph facts of the repository and restarting the server (in-memory cache empty); compared decompressed zstd JSON bytes.

## Findings (generic server behaviour, not project specific)

1. **Incremental != full (bug).** For both PHP replays the incremental graph of the final commit differs from the from-scratch graph
   (decompressed JSON 15,099,665 vs 15,100,387 bytes). Reproduction: `benchmarks/graph/incr_diff.py` (result in
   `incremental_diff_php-hist-g6.json`): the tip is rebuilt from its parent's graph, then compared with the scratch build. 19 file entries differ,
   only in `links.deps_paths`: the full build lists `integrations/ui-runner/package.json` (a file added by the final commit `0b671912`),
   the incremental build does not (first differing entry: `docker/agent-gateway/checks.test.cjs`; edges and imports are identical, 20383 edges both).
   `deps_paths` is the invalidation set of a file, so a later change to such a manifest would not relink these files in an incremental chain.
2. **Partial graph race.** With the default 2 s pollers, 22 of 30 replay pushes stored `built_from = null`: the default-tip builder runs before the search index of the
   push is complete, stores a partial graph (`pending > 0`), and the completion rebuild starts from that partial graph of the same commit, so no
   ancestor is used and about 95 % of files are relinked. With `FULLREPO_GRAPH_INTERVAL_MS=6000` (php-hist-g6) all 30 builds are incremental.
3. **Incremental relink is nearly full.** Even incremental builds relink about 2080 of 2295 PHP files per commit (median); graph build p50 about 0.7 s versus 0.7-3.4 s for a scratch build
   with cached facts, so the gain is small for PHP because candidate resolution is project-wide.
4. **Orphan/contention note.** An earlier attempt had an orphan server consuming CPU; all numbers here are from the final clean run (fresh DB `fullrepo_bench2`). Other agents were building
   Rust on the same machine during the run, so timings carry some noise. macOS `ps` RSS is reported with compression, so "steady" RSS can be lower than the in-memory graph cache size.
5. **Graph request auth cost.** PAT-authenticated requests cost about 70 ms each versus about 3.5 ms with a JWT (p50 72-79 ms for `graph/map`, see `graph_map_with_pat_auth` in `perf.json`); the latency tables use a JWT to isolate graph cost.
