# M — Repository Map & Code Dependency Graph: contract

Plan and owner decisions: `docs/AI-NATIVE-MN-PLAN.md`. Shared types (part of this contract, do not change without
Opus): `cli/crates/fullrepo-server/src/graph/model.rs`. Code/API names English, UI/docs text Azerbaijani.

Principles (non-negotiable):
- Never present a guess as a fact. `exact` = static import resolved to an existing file; `resolved` = name bound by an
  import (or the same file/namespace) to a definition that exists; `candidate` = the only definition of that name in the
  language, not bound by any import. Several definitions → `ambiguous` (no edge). Runtime-computed → `dynamic` (no edge).
- A file of an unsupported language, a blob that is not indexed yet, or a truncated facts list is reported as
  "not analyzed" in `coverage`, never as "no dependencies".
- No client-specific logic, no AI model, no new external service. New crates only with Opus approval (none expected:
  `serde_json` + `zstd` are already dependencies).
- Read permission and `search::visible()` on every request; caches never hold permissions and are keyed by repository id.

Work split (round 1):
- **Part A — Codex:** `src/graph/lang.rs` + `src/graph/lang/{lexer,php,js,rust,python,csharp}.rs` (Q: `java.rs`): `extract` and `link`
  (signatures already in `lang.rs`), with unit and golden tests. Pure functions, no I/O.
- **Part B — Sonnet:** migration, facts store, builder (full + incremental), worker, cache, REST, MCP, contract tests,
  `docs/MCP.md`, `contract-tests/API.md`, `deploy/README.md`. Uses only `lang::extract` / `lang::link` and `model.rs`.
  Until Part A is merged these return empty values — tests that need real analysis must still be written and will pass
  after the merge (mark which ones in the report).
- Round 2 (later): web panels, M5 accuracy + benchmark.

---

## Part A — analyzers

### A1. Lexer (`lang/lexer.rs`)
One pass per language family producing a "code view" of the content: comments and string/char/template literal contents
blanked (newlines preserved so line numbers stay correct; the literal itself is still returned for import specifiers),
plus bracket depth for `{}` languages and indentation blocks for Python. Must handle: nested block comments (Rust),
raw strings (`r#"…"#`), template literals with `${…}` (JS — code inside `${}` stays code), heredoc/nowdoc (PHP),
verbatim/interpolated strings (`@"…"`, `$"…{x}…"`, `"""…"""` C# 11), triple-quoted strings and f-strings (Python),
`?>`…`<?php` HTML sections (PHP: outside `<?php` is not code). Never panic on any input (fuzz-style test with random
bytes and truncated files). Linear time.

### A2. `extract(lang, content) -> BlobFacts`
- **Symbols** with `end_line`: brace languages = line of the matching `}` of the declaration's body (a declaration
  without a body, e.g. `fn f();`, abstract method, `interface` method signature → `end_line = line`); Python = last
  non-blank line of the indented block. Kinds and names must agree with H2 (`src/search/symbols.rs`) for the same
  declarations; methods inside classes/impls/traits get `kind = "method"` and `container`. Arrow functions assigned to
  `const` in JS → `function`. `exported`: Rust `pub` (any form), JS `export`, PHP/C# not `private`/`protected`
  (top-level class = true), Python name not starting with `_`.
- **Imports**:
  - JS: `import … from 's'`, `import 's'`, `export … from 's'`, `export * from 's'` (glob), `require('s')` with a literal,
    `import('s')` with a literal (Module). `import(expr)` / `require(expr)` → dynamic. Type-only imports included.
  - Python: `import a.b`, `import a.b as c`, `from a.b import x, y as z`, `from . import x`, `from ..a import *` (glob).
    `importlib.import_module(...)`, `__import__(...)` → dynamic.
  - Rust: `use` trees fully expanded (`use a::{b, c::{d as e}, *}` → one ImportFact per leaf path; spec = full path
    without the leaf name, names = leaf); `mod x;` → ModDecl (spec `x`, respecting `#[path = "…"]` → spec = that path);
    `extern crate x;` → Module. Macros are not expanded.
  - PHP: `use A\B\C;`, `use A\B\{C, D as E};`, `use function …`, `use const …` → Namespace (spec = `A\B`, names = C…;
    single `use A\B\C` → spec `A\B`, name `C`); `require/include(_once)` with a literal or `__DIR__ . '/x.php'` → Include
    (spec = path as written, `__DIR__ . '/x.php'` → `./x.php`); any other include expression → dynamic.
  - C#: `using A.B;` → Namespace spec `A.B`; `using X = A.B.C;` → Namespace spec `A.B`, name `C`, alias `X`;
    `using static A.B.C;` → Namespace spec `A.B`, name `C`; `global using` same. `namespace A.B;` / `namespace A.B {`
    → `BlobFacts::namespace`.
- **Refs** (distinct by name+qualifier+kind+in_symbol, first line): calls `name(` / `a::b::name(` / `obj.name(` /
  `Class::name(` / `$obj->name(` / `new Name(` (Type), type positions where cheap to detect (`: Name`, `<Name>`,
  `-> Name`, `extends Name`, `implements A, B`, Rust `impl Trait for Type` → Implements to Trait + Type ref,
  C# `class X : Base, IFoo` → Extends Base, Implements IFoo when the name starts with `I` + uppercase, else Extends),
  PHP `Name::` static. Keywords and language builtins are not refs (`if(`, `print(`, `len(`, `console`, `Some(`…):
  keep a small per-language stoplist. Receivers `self`/`this`/`$this`/`base`/`super` → qualifier `self`/`this`.
- **Dynamic**: the cases above plus JS `obj[expr](`, Python `getattr(`/`setattr(`/`eval(`/`exec(`, PHP `$fn(`,
  `call_user_func`, `$obj->$name(`, `new $class`, C# `Activator.CreateInstance`, `GetType().GetMethod`, `dynamic`
  typed calls, Rust none (macros are not dynamic, just not expanded).
- Limits `MAX_*` from `model.rs` → `truncated = true`. Output deterministic (same input → identical facts).

### A3. `link(path, lang, facts, view) -> FileLinks`
Record every path probed (found or not, including config files) in `deps_paths` and every name looked up via
`view.definitions` in `deps_names` (sorted, deduplicated). Import resolution:
- **JS**: relative (`./`, `../`): try exact, then extensions `.ts .tsx .d.ts .js .jsx .mjs .cjs .mts .cts`, then
  `/index.*` with the same list; `.js` written but `.ts` present (TS ESM) → the `.ts`. Non-relative: nearest
  `tsconfig.json`/`jsconfig.json` upward from the file (`compilerOptions.baseUrl`, `paths` with one `*`; JSON with
  comments and trailing commas tolerated; `extends` followed one level within the repo) → probe like relative; workspace
  packages: a `package.json` in the repo whose `name` equals the bare specifier's package → its `source`/`module`/`main`
  or `src/index.*`/`index.*`. Otherwise External.
- **Python**: relative imports from the file's package; absolute: probe `a/b.py`, `a/b/__init__.py`, `a/b.pyi` under
  roots = repo root, `src/`, and every directory containing `pyproject.toml`/`setup.py`; `from a import x` where
  `a/x.py` exists → that file too. Otherwise External.
- **Rust**: crate root = nearest `src/lib.rs` / `src/main.rs` (or `[lib] path` / `[[bin]] path` from the nearest
  `Cargo.toml`); `mod x;` → `x.rs` or `x/mod.rs` next to the declaring file (for `mod.rs`/`lib.rs`/`main.rs` the same
  dir, else `<file stem>/`); `crate::`, `self::`, `super::` walk the module tree; first segment equal to a workspace
  crate (`[package] name` of a `Cargo.toml` in the repo, `-` → `_`) → that crate root; `std`/`core`/`alloc` and other
  crates → External. A path resolves to the deepest existing module file; the remaining segment is the imported name.
- **PHP**: Include → relative to the file (and repo root for non-relative). Namespace: `composer.json` `autoload` and
  `autoload-dev` `psr-4` (prefix → dirs, relative to that composer.json) → `<dir>/<rest of name>.php`; if not found,
  files whose `namespace` equals the spec and that define the name (`view.namespace_files` + facts) — unique → Exact,
  several → Unresolved with the names added as ambiguous refs. Otherwise External.
- **C#**: `using A.B` → `Namespace{A.B}` if `view.namespace_files(Csharp, "A.B")` is non-empty, else External. Alias /
  static imports of a type → Exact to the unique file in that namespace defining it.
- **Java** (Q): `import a.b.C` → Exact to the unique file of package `a.b` defining type `C`; otherwise `a.b` is
  read as a class (`import static a.b.C.m`, nested `import a.Outer.Inner`) → Exact to that class's file, whose members
  the unqualified names of the import bind. `import a.b.*` → `Namespace{a.b}` if the package exists. Else External.
- Every import edge: `Edge{kind:"import", to_symbol: None, confidence: Exact}` per resolved path (not for Namespace).

Reference linking, for each ref in order (first rule that applies):
1. Defined in this file (top-level or the same container for `self`/`this`) → no edge (intra-file calls are not stored
   in round 1).
2. Name (or alias) bound by an import resolved to file T, and T's facts define it → `Resolved` edge to that symbol. For
   a glob import, if T defines it → `Resolved`. Qualified refs (`a::b::f`, `Foo::bar`, `Module.f`, `App\X\f`): resolve
   the qualifier through imports/module tree to T → `Resolved` if T defines the name (methods: the class must be found
   first, then a method of that class named `name`).
3. PHP/C#: same namespace or a `using`d namespace contains exactly one file defining the name → `Resolved`; several →
   ambiguous.
4. `view.definitions(lang, name)`: exactly one outside this file → `Candidate`; several → `Ambiguous{definitions:n}`;
   none → nothing (external/builtin).
- Receivers that are variables (`obj.f()` / `$obj->f()` where obj is not an imported/known type) get **no edge at all**,
  not even a Candidate (decided after the real-code check: such guesses were almost always wrong). Rule 4 only looks at
  definitions in the same project root (directory of the nearest `Cargo.toml`/`package.json`/`composer.json`/
  `pyproject.toml`). Never upgrade a Candidate to Resolved by name similarity. A name bound by an external/unresolved
  import never gets a Candidate.
- Rust crate roots: `[lib]`/`[[bin]]`/default targets (deduplicated); with several targets the file belongs to the one
  whose `mod` declares its top module; every file directly in `tests/`, `examples/`, `benches/`, `src/bin/` is its own root.
- Output deterministic; edges sorted by (line, to_path, to_symbol).

**Q additions (search & graph quality, `docs/AI-NATIVE-Q-CONTRACT.md`).** Extraction: parameters (also generic and
destructured ones), `let`/`const`/`var`, loop, lambda and closure bindings, Python assignments and PHP variables that
hold a closure are local; a call to a local name is no reference and a PHP closure variable call is not dynamic;
`getattr(x, "literal")` is not dynamic. Declarations shaped like calls are no references (JS/C# `name(a) {`, C#
`name(a) =>`, Rust enum variants and patterns `Variant(x) =>`). New references: JSX elements with attributes or
self-closing (`<Card x={y} />`, kind call), PHP/C# parameter and local types (`Request $r`, `Reason reason`), Rust types
behind `&`/`mut`/`dyn`/`impl`, the type in front of `Type::item` (Rust) and `Type.Member` (C#), Rust `Type::new`, PHP
`use Trait;` in a class body (kind extends), JS `export { a as b } from` names. Linking: re-exports are followed up to
three hops (`from .app import Flask as Flask`, `export … from`, `pub use`, Rust modules re-exported or declared inline);
an explicit import shadows a glob import; a Rust path that starts with a module declared in the file resolves there
before a crate of that name; `self`/`this`/`Self` methods missing in the own class are looked up in linked base classes,
traits and interfaces and (Rust) other `impl Type` blocks of the crate; C# calls without receiver are own-class
methods and C# sees enclosing namespaces; several definitions in one file resolve to the first. Rule 4 is narrowed: no
guess for a name an import binds whose target lacks it, for a name the file declares, for a language-provided name
(Rust prelude, Python builtins, JS globals, common C# system types), for a qualified path whose first segment is not a
project name, for any qualified Rust path; and only symbols of a fitting kind are guessed (calls without receiver →
free functions, or types in Python/Rust; type positions → types; receiver calls → methods).

### A tests
Per language a golden fixture set in `cli/crates/fullrepo-server/tests/fixtures/graph/<lang>/` (small realistic
projects: composer PSR-4 app, TS app with tsconfig paths + index files + workspace package, Rust workspace with two
crates and nested modules, Python package with relative imports, C# solution with namespaces) and expected JSON
(`extract` per file + `link` per file with an in-memory `View`). Plus negative cases: commented-out imports, imports in
strings, same name in two files → ambiguous, `obj.method()` → at most candidate, dynamic forms, syntax errors and
truncated files (no panic, best effort). Unit tests for the lexer edge cases in A1. `cargo clippy -D warnings` clean.

---

## Part B — storage, builder, API, MCP

### B1. Migration `0015_graph.sql`
```sql
CREATE TABLE fullrepo_graph_facts (
    blob_id    bigint NOT NULL REFERENCES fullrepo_blobs(id) ON DELETE CASCADE,
    lang       varchar(16) NOT NULL,
    version    integer NOT NULL,
    data       bytea NOT NULL,          -- zstd(serde_json(BlobFacts))
    created_at timestamp NOT NULL,
    PRIMARY KEY (blob_id, lang)
);
CREATE TABLE fullrepo_graph_snapshots (
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    commit_id     varchar(128) NOT NULL,
    version       integer NOT NULL,
    built_from    varchar(128),         -- ancestor graph used for the incremental build, NULL = full build
    data          bytea NOT NULL,       -- zstd(serde_json(StoredGraph))
    stats         jsonb NOT NULL,       -- {files, analyzed, edges, bytes, millis, relinked}
    built_at      timestamp NOT NULL,
    last_used_at  timestamp NOT NULL,
    PRIMARY KEY (repository_id, commit_id)
);
```
(Check the real names of the blobs/repositories tables in 0001.) Facts are per repository blob id — never shared across
repositories.

### B2. Facts
`facts(blob, lang)`: row with current `EXTRACTOR_VERSION` → decode; else read the text from
`fullrepo_search_blobs.content` (status `text`; not indexed yet → "pending", binary/too_large → "not analyzed"), run
`lang::extract` in `spawn_blocking`, upsert. Batch loading (one query for many blob ids). Never read storage files.

### B3. Commit graph (`src/graph.rs` + `src/graph/*.rs`)
`StoredGraph { version, commit, files: BTreeMap<path, FileEntry>, pending: Vec<path>, unsupported: u32, generated: Vec<path> }`,
`FileEntry { hash, lang, symbols: Vec<SymbolFact>, namespace, links: FileLinks, dynamic: Vec<DynamicFact>, truncated }`.
In memory: `Graph` = StoredGraph + derived indexes built on load (dependents: to_path → [(from_path, edge idx)],
definitions: (lang, name) → [(path, symbol)], namespace files, config paths). The builder's `View` implementation is
over the new commit's snapshot (`exists` = path in snapshot, `facts` from the graph being built, `config` = blob text
of that config file read from `fullrepo_search_blobs`).

- **Full build** (no usable ancestor): facts for every supported file (pending blobs → listed in `pending`, the graph
  is still stored and marked partial), then `link` every file.
- **Incremental build** from the nearest stored ancestor A (walk `parent` up to 50 commits; first-parent only;
  same `GRAPH_VERSION`, same generated files): changed = `path_rules::changed_paths(A.files, C.files)`; changed
  names (Q) = names whose definitions differ between the old and new version of a changed file (kind, export flag,
  container), all names of a file whose namespace changed plus `namespace <ns>` markers for the old and new namespace;
  relink set = changed files ∪ files whose `deps_paths` ∩ changed ≠ ∅ ∪ files whose `deps_names` ∩ changed names ≠ ∅
  ∪ files that were `pending` in A. A linker records as `deps_paths` every file whose symbols an edge points into
  (also guessed ones) and, for namespace lookups, only the files that define the name; a C# `using` of a namespace
  records `namespace <ns>`. Load facts only for files in the relink set.
  Correctness requirement: an incremental build must produce a graph identical to a full build of the same commit
  (contract test compares both after a series of pushes with adds, deletes, renames, config changes).
- A graph that still has `pending` files is rebuilt (incrementally from itself) when those blobs get indexed.
- Concurrency: one build per (repository, commit) at a time (in-process lock map); others wait or receive `building`.

### B4. When graphs are built
- Background worker (spawned next to the search indexer in `main.rs`, same stop token; `fullrepo.graph.enabled`):
  every `interval-ms`, for each repository whose default-branch tip has no current graph → build. Never blocks push.
- Other refs: on the first request. If the build does not finish within `request-build-timeout-ms` (default 3000) the
  response is `{"status":"building", ...}` (HTTP 200, no partial results) and the build continues in the background.
- Retention: per repository keep the default-branch tip graph plus the most recently used up to `max-stored-per-repo`
  (default 8); delete the rest (by `last_used_at`, updated at most once a minute per graph).

### B5. In-memory cache
Weighted LRU of `Arc<Graph>` keyed by (repository_id, commit_id), same model as `search::SnapshotCache`
(`max-entries` 8, `max-bytes` 64 MiB, oversize graphs are not cached, live-bytes accounting). Admin metrics in
`GET /api/admin/graph/cache` (system admin only). Reuse the snapshot cache code if it can be made generic without
changing its behavior; otherwise keep a separate small implementation.

### B6. REST (read access; `ref` defaults to the default branch; all responses include `commit` and `coverage`)
`coverage = {"files": n, "analyzed": n, "pending": n, "unsupported": n, "generated": n, "truncated": n, "languages": ["php", …],
"graph": "ready"|"partial"}`. Paths are repository paths; lists have `limit` (default 100, max 500) and report
`"truncated": {"total": n, "shown": n}` when cut. Symbols are referred to as `{"path","name","kind","line","endLine"}`.

| Endpoint | Response |
|---|---|
| `GET /api/repositories/{key}/graph/status?ref` | `{commit, status: ready\|partial\|building\|pending_index\|failed, coverage, builtFrom, stats}` |
| `GET …/graph/map?ref&path&depth` (depth 1–4, default 2) | `{commit, coverage, dirs:[{path, files, languages:{lang:n}, symbols, exported:[up to 10 names], entryPoints:[paths]}], dirDeps:[{from, to, edges}]}` — dirs under `path` to `depth`; `dirDeps` aggregated at that depth from exact+resolved edges only |
| `GET …/graph/file?ref&path&include=candidates` | `{commit, coverage, path, lang, analyzed, symbols:[…], imports:[{spec, line, status, paths?, namespace?}], uses:[{path, symbol?, line, kind, confidence}], usedBy:[{path, symbol?, line, kind, confidence}], ambiguous:[{name, line, definitions}], dynamic:[{line, reason}]}` |
| `GET …/graph/symbol?ref&path&name&include=candidates` | `{commit, coverage, definition:{…}, references:[{path, symbol?, line, kind, confidence}], ambiguous:{count}}` — `name` may be `Class.method` for methods; several matches in the file → 400 `ambiguous_symbol` listing them |
| `GET …/graph/impact?ref&paths=a,b` / `&symbol=path#name` / `&base&head`, `&depth` (1–5, default 2) `&include=candidates` | `{commit, coverage, changed:[{path, symbols:[…], status: added\|modified\|deleted}], impacted:[{path, symbol?, distance, confidence, via:[path#symbol …]}], candidates:[…] (only with include), dynamic:[{path, line, reason}] (in impacted/changed files), notAnalyzed:[paths]}` |

Build limits (J1): a build is aborted after `fullrepo.graph.max-build-ms` (default 120000) or at shutdown; nothing partial is
stored. While it runs, requests that triggered it answer `status: "building"`. After a timeout every graph endpoint
answers `{"status":"failed","reason":"timeout","commit","ref"}` (status adds `coverage/builtFrom/stats: null`) until a
backoff has passed (1 min, doubling per repeated timeout, max 1 h, in memory); the next request or worker pass then
builds again. MCP tools report it as a text result, not an error.

Impact semantics: reverse BFS over edges; a hop's confidence = the weakest on the path; without `include=candidates`
only exact/resolved paths are followed. Symbol start: references to that symbol; file start: every edge to the file
(import edges + symbol edges). `base&head`: changed files from `compare`; for modified files the changed line ranges
(`fullrepo_core::line_merge::line_changes` on old/new text) intersected with symbol ranges of the new version, plus
symbols that exist only in the old version (old facts by blob) → start symbols; changes outside any symbol → file
start. Results sorted by distance, then confidence, then path; `via` is the shortest chain (max 5 elements).
Errors: unknown ref → 404 `commit_not_found`; unknown path → 404 `file_not_found`; bad params → 400 `invalid_field`.
Audit: one `graph.<endpoint>` read event per request via the existing middleware (no paths of other repos, no content).

### B7. MCP (read-only, all count toward the existing limits; registry `src/mcp/tools.rs`)
| Tool | Args | Maps to |
|---|---|---|
| `get_repo_map` | `repo`, `ref?`, `path?`, `depth?` | /graph/map |
| `get_dependencies` | `repo`, `path`, `ref?`, `direction?` (imports\|dependents\|both, default both), `includeCandidates?` | /graph/file (drops the unused half) |
| `find_references` | `repo`, `path`, `symbol`, `ref?`, `includeCandidates?` | /graph/symbol |
| `get_impact` | `repo`, `ref?`, `paths?` (array), `symbol?` (`path#name`), `base?`, `head?`, `depth?`, `includeCandidates?` | /graph/impact |
Descriptions state the confidence levels and that `candidate` is a guess. When the graph is building the tool result
says so in one line. Update the server MCP instructions: "Don't read the whole repository: `get_repo_map` →
`get_impact`/`get_dependencies` → `read_file` with `startLine`/`endLine`". `docs/MCP.md` (Azerbaijani): new section.

### B8. Config (`fullrepo.graph.*`, env overrides like `search`)
`enabled` (true), `interval-ms` (2000), `max-stored-per-repo` (8), `request-build-timeout-ms` (3000),
`max-impact-depth` (5), `cache.max-entries` (8), `cache.max-bytes` (64 MiB). Document in `deploy/README.md`.

### B9. Tests
- Server integration tests (`tests/graph_map.rs` — `tests/graph.rs` is the commit-graph test, don't touch it): build on
  push in the background, status transitions, map/file/symbol/impact shapes, include=candidates, base..head impact,
  incremental == full (see B3), pending blobs → partial then complete, retention, graph cache metrics admin-only.
- **Isolation (owner requirement):** two repositories with identical content and identical commit structure: graphs,
  facts rows and cache entries are separate (deleting/changing one does not affect the other); a user without access to
  repo B gets 404/403 from every graph endpoint and MCP tool for B even when B's graph is cached; a task token scoped to
  repo A cannot read B's graph; no response for A ever contains a path that exists only in B.
- Contract tests (`contract-tests/`): one scenario per endpoint + MCP tools listing; update `contract-tests/API.md`.
- `cargo clippy --workspace -D warnings`, `cargo test -p fullrepo-server`, contract tests green.

Non-goals for round 1: web UI, intra-file call edges, languages outside the five, tree-sitter, cross-repository graphs.

## Implementation notes (round 1, 2026-12-03)
Deviations accepted from Part B: bad parameters → 400 `invalid_request` with `field` (same as search); unanalyzed file
→ key `reason`; `truncated` keyed per list `{list: {total, shown}}`; `FileEntry` also keeps `imports`; `StoredGraph.skipped`
(binary/too large); 404 `symbol_not_found`; impact `candidates` always a separate list; the incremental builder does not
relink dependents of a file whose symbols/imports/namespace/dynamic facts are unchanged (safe: linkers never read other
files' `refs`). Golden fixtures can be regenerated with `GRAPH_BLESS=1 cargo test -p fullrepo-server --lib golden`.

Real-code check (FullRepo's own code): web TS — 64 files, 334 exact imports, 404 resolved refs, a sample of 40 resolved
edges all correct, unresolved only `.png`/`.css` assets. Rust workspace — 178 files; fixes made during review: duplicate
crate roots, multi-bin crates, Cargo auto-target roots (unresolved imports 662 → 1), no candidates for variable receivers
or across project roots. Formal precision/recall measurement and PHP/Python/C# real projects: M5.
