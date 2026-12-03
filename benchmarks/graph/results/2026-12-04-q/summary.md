# Q — search & graph quality: targeted measurement (2026-12-04)

Not the full benchmark (that runs after all optimization phases). Offline `graph_dump` (release) before (`main`
876df59) and after Q on the sources the analyzer may be run on here: flask (49943b5) and ripgrep (3e85c6c) from
`FullRepo-bench`, FullRepo's own `cli` (snapshot of 876df59) and FullRepo's own TS (`web`, `vscode`). The M5 projects
of other products were not opened (scope rule); their judged rows are not re-checked.

## M5 judged rows, re-checked (`rejudge.py`)

`rejudge.py <results> <project> <dump> <source-root> [<baseline dump>]` takes every M5 judged row whose source line is
unchanged and reports whether the analyzer still makes the same claim. Output: `rejudge.txt`.

| Project | rows judged wrong in M5 | still claimed after Q | rows judged correct | lost after Q |
|---|---|---|---|---|
| flask | 32 (18 ambiguous, 6 candidate, 8 dynamic) | 0 | 63 | 1 ambiguous (now a same-file reference) |
| ripgrep | 33 (17 ambiguous, 16 candidate) | 0 | 47 | 3 ambiguous (`S::Error::f` on a generic), 1 candidate (`jsont::Begin` struct literal) |
| fullrepo-cli | 20 (18 ambiguous, 2 candidate) | 0 | 52 | 0 |

The 4 "unclear" flask rows (pytest fixture called by parameter name) are gone too: the parameter is a local name now.
Correct candidates did not disappear; 30 of them became `resolved` (re-exports, `impl` blocks, base classes).

## Totals (edges by confidence, markers, extracted references)

`totals.txt`:

| Project | resolved | candidate | ambiguous | dynamic | refs |
|---|---|---|---|---|---|
| flask | 195 → 550 | 37 → 1 | 67 → 2 | 27 → 16 | 3 773 → 3 636 |
| ripgrep | 608 → 1 854 | 68 → 0 | 33 → 0 | 0 → 0 | 12 114 → 15 844 |
| fullrepo-cli | 1 967 → 4 588 | 480 → 6 | 269 → 4 | 14 → 13 | 26 473 → 30 614 |
| FullRepo TS | 452 → 709 | 2 → 0 | 1 → 0 | 0 | 2 790 → 3 155 |

Exact import edges: flask and TS unchanged, ripgrep 370 → 373, fullrepo-cli 828 → 903 (`mod common; use common::*`).

## Precision of the new resolved edges

Random samples of edges that are new in `resolved` (seeds 7 and 11), checked against the sources: flask 40, ripgrep 45,
fullrepo-cli 25, TS 30 — 140 edges, 0 wrong. Typical sources: package re-exports (`flask.Flask`,
`grep_regex::RegexMatcher`), `Type::new` and `Type::Variant`, parameter types behind `&`, JSX elements, methods of base
classes and other `impl` blocks, helpers from `use common::*`. Edges that disappeared from `resolved`: enum variant
declarations that had been bound to structs of the same name (wrong before), and first-line moves (the deduplicated
reference now starts at an earlier line of the same symbol). In TS, 79 bare `<Box>` edges changed kind from `type` to
`call` (JSX).

## Incremental relinking

Unit test `graph::build::tests::namespaces_and_reexports_relink_only_their_dependents` (real analyzers): ten files in
the same PHP namespace that never look at the changed names are no longer relinked by a body change, a new class, a
class moving namespace, a C# namespace appearing/disappearing or a renamed Python re-export; every step equals a full
build. Before Q every changed file with a namespace relinked all files of that language with a namespace (M5 PHP
replay: ~2082 of 2295 per commit). The replay itself belongs to the full benchmark.

## Java, Next.js, Angular (added after the first Q report)

Public sources in `FullRepo-bench/src`: gson `ed271aa1fd99` (Java, 271 files), vercel/commerce `f7521d57d29f`
(Next.js app router), gothinkster/angular-realworld-example-app `a7a19c511b0b` (Angular standalone components). No
`node_modules` were installed, so imports are checked against simplified independent oracles (`java_oracle.py`: package
declaration + file name; `ts_oracle.py`: relative/baseUrl path with extension and index probing). Output: `frameworks.txt`.

| Project | Imports matching the oracle | Edges before → after (non-import) | Ambiguous |
|---|---|---|---|
| gson (Java, new analyzer) | 1 147 / 1 147 resolved, 0 extra | — → type 3 991, call 341, extends 67, implements 76 | 0 |
| commerce (Next.js) | 210 / 210 | call 58 → 91, type 38 → 38 | 0 |
| angular-realworld | 282 / 282 (all 11 lazy `loadComponent`/`loadChildren` imports exact) | type 40 → 59 | 0 |

Gaps found and fixed: TS default exports (`import Footer from`) bound no symbol (33 JSX uses in commerce);
TS constructor parameter properties (`constructor(private readonly s: UserService)`) were no type references (Angular
DI); nested Java/C# types counted as namespace members (22 ambiguous in gson) and nested type imports did not resolve
(`import a.TestTypes.BagOfPrimitives`); generic bounds (`<? extends T>`) were `extends` edges. Samples checked by hand: gson
45 edges + 8 dynamic markers, commerce 14, angular 14 new edges — 0 wrong. Remaining limit: member calls through
fields (`this.userService.login()`, Java `repo.find()`) need receiver types and stay unlinked (backlog "value refs").

## Incremental relink on real commits

`graph::build::tests::replay_git_history` (ignored; `REPLAY_REPO=<git repo>`) builds each of the last 20 first-parent
commits from its parent's graph and from scratch with the real analyzers and requires equal graphs. Same test on `main`
876df59 (before Q) for comparison.

| Repository (20 commits) | changed analyzed files | files linked, before Q | after Q | full builds |
|---|---|---|---|---|
| slimphp/Slim `74fd3afe697f` (PHP) | 25 | 2 000 | 66 | 2 500 |
| gson `ed271aa1fd99` (Java, Q only) | 68 | — | 614 | 5 371 |

All incremental graphs equal the full builds. Before Q every PHP edit relinked all 125 namespaced files; four
`composer.json` dependency bumps relinked everything too. Q also compares only what the linkers read from config files
(`config_projection`: composer `autoload` PSR-4, `package.json` name/entry fields, tsconfig `extends`/`baseUrl`/`paths`,
Cargo package name/lib/bin paths, pyproject presence), so those four commits relink 0 files.
Output: `replay-slim-before.txt`, `replay-slim-after.txt`, `replay-gson-after.txt`.
