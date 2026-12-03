# M5 — Dependency graph: accuracy, resources, AI context (method)

Goal: measure the universal analyzer on real projects. **No project-specific code or tuning in FullRepo** — if a
measurement shows a general analyzer bug, report it (file, line, minimal example); fixes are made separately and the
measurement is repeated. Project paths are arguments of the tools, never constants in FullRepo code.

## Projects (read-only; never modify them)
| Lang | Path | Notes |
|---|---|---|
| PHP | `/Users/ismile/PhpStormProjects/LifeHub` | ~2200 PHP files, git history (709 commits), `vendor/composer/autoload_classmap.php` exists |
| TS | `/Users/ismile/IdeaProjects/LifeHub/aihub/web` | ~230 TS/TSX files, `node_modules/typescript` installed |
| C# | `/Users/ismile/IdeaProjects/LifeHub/aihub` | ~520 .cs files (ignore its `web/`, `browser-runner/` TS parts for C# numbers) |
| Rust | `/Users/ismile/IdeaProjects/FullRepo-bench/src/ripgrep` | public clone (analyzer was not tuned on it) |
| Python | `/Users/ismile/IdeaProjects/FullRepo-bench/src/flask` | public clone |
| Rust (secondary) | `/Users/ismile/IdeaProjects/FullRepo/cli` | analyzer was reviewed on it — report separately |

**File set (rule added after the first run found `.next/` build output and `.env` in the TS/C#/PHP copies):** if the
project is a git repository, take exactly `git ls-files -co --exclude-standard` (tracked + untracked-not-ignored);
otherwise walk the tree. In both cases also drop VCS metadata dirs (`.git`, `.vcs`, `.fullrepo`, `.hg`, `.svn`).
Report per project: files taken, files dropped by the ignore rule (count + top directories). Additionally excluded everywhere: `.git`, `vendor`, `node_modules`, `dist`, `build`, `bin`, `obj`, `target`, `storage`, `.venv`,
`venv`, files > 1 MiB, binary files (same rules as the search indexer).

Output: `benchmarks/graph/results/<date>/` (JSON + one `summary.md`). Tools live in `benchmarks/graph/`.

## 1. Accuracy (offline, no database)
`cli/crates/fullrepo-server/examples/graph_dump.rs`: walks a directory, builds an in-memory `View` exactly like the
builder (supported files + config files), runs `lang::extract` + `lang::link`, prints JSON (per file: lang, symbols,
imports with link status, edges with confidence, ambiguous, dynamic, truncated, timings).

**Import resolution vs independent oracles** (precision = correct exact / all exact; recall = oracle-resolved
in-repo imports we resolved correctly / all oracle-resolved in-repo imports; also count oracle-unresolvable imports):
- PHP: `use` statements extracted with PHP's own tokenizer (`token_get_all`), resolved via composer's
  `autoload_classmap.php` (+ PSR-4 maps from `vendor/composer/autoload_psr4.php`); only targets inside the project count.
- TS: `ts.preProcessFile` for import extraction + `ts.resolveModuleName` with the project's tsconfig (use the project's
  own `node_modules/typescript`, run with node; don't install anything).
- Python: `ast` for import extraction; resolution by standard path rules over roots (project root, `src/`) — never
  import or execute project code.
- Rust, C#: no oracle → manual sample (section 2) only.

**Reference edges (calls/types/extends)**: no automatic oracle. Produce a reproducible random sample (fixed seed) per
language: 40 `resolved` edges, 20 `candidate` edges, 20 `ambiguous`, 20 `dynamic` markers, plus 10 random files for
recall (all cross-file references to project-defined symbols in those files). Each sample row has path, line, the
source line text and the claimed target (path + symbol + its declaration line text) so a reviewer can judge without
running anything. Judging is done separately (section 2).

**Dynamic calls**: count per language; also grep-style independent counts of common dynamic forms (PHP `$$`,
`->$`, `call_user_func`, `new $`; JS `import(`, `require(` non-literal, `[...](`; Python `getattr(`, `importlib`;
C# `Activator.`, `GetMethod(`, `dynamic `) to estimate missed dynamic sites.

**Extraction speed**: files/s and MB/s for extract and link per language (release build), peak RSS of the dump process.

## 2. Manual judging (reviewer)
For each sample row: correct / wrong / unclear + one-line reason. Report precision per confidence level and
language, recall on the 10-file sets, false-positive patterns (generalizable analyzer bugs), false-negative patterns.

## 3. Server resources and incremental indexing (live server, test Postgres)
Release server on a fresh database (disk-backed temporary Postgres container if the tmpfs one is too small). For each
project: push the working tree (copy with exclusions) as one commit through the `fullrepo` CLI; measure time until
search index done and graph `ready`, server RSS (sampled every 200 ms: peak and steady), DB size per table
(`pg_total_relation_size` of search blobs/symbols, graph facts, graph snapshots), stored graph size, cache metrics.
Query latency p50/p95 (warm, 200 requests each) for `graph/map`, `graph/file`, `graph/symbol`, `graph/impact`
(paths and symbol), and `search` for comparison.

**Incremental (PHP history replay)**: export the PHP project's last 30 commits in order (`git archive` per commit into a
temp dir, apply as a FullRepo commit, push). Per push: changed files, graph build millis, relinked files
(`stats.relinked`), facts extracted, push latency (must not grow with graph work). Then verify
incremental == full for the final commit: rebuild the same commit from scratch (no ancestor) and compare the stored
graphs (decompressed JSON) byte for byte.

## 4. AI context: Smart Search only vs Smart Search + Graph
Same tasks, two agents each, identical instructions except the tool set:
- A: `search`, `get_file_outline`, `read_file`, `get_tree` (H tools).
- B: A + `get_repo_map`, `get_dependencies`, `find_references`, `get_impact`.
Agents call tools only through a wrapper (`benchmarks/graph/mcp.sh <tool> '<json args>'`) that calls the server's MCP
endpoint and appends `{tool, args, responseBytes, ms}` to a log. Metrics: bytes read, tool calls, and **correctness**
against a ground truth prepared beforehand from the source tree with grep/manual reading (independent of FullRepo):
precision and recall of the answer's file/symbol list. Tasks (impact-style, at least): 2 PHP, 1 TS, 1 Rust, 1 C#.
Example: "If `<Class::method>` changes its signature, which files/methods must be updated?".

## Report
`summary.md`: tables per section, method notes, limitations, and a list of analyzer issues found (generic, with
minimal examples). Numbers only from runs; no estimates presented as measurements.
