# M5 section 1 · Offline accuracy · 2026-12-03

Six read-only working-tree inputs. Release analyzer on macOS arm64, with no database. Source paths are the six entries in the benchmark method. The abbreviated Git HEADs identify the checkouts. The working-tree file set can include local edits.

## Import resolution

| Project | Language | HEAD | Correct exact / all exact | Precision | Oracle in-repo resolved | Recall | Oracle unresolvable |
|---|---|---|---:|---:|---:|---:|---:|
| lifehub-php | PHP | `0b67191257f7` | 5,846 / 5,846 | 100.00% | 5,846 | 100.00% | 5,642 |
| aihub-ts | TS/JS | `f874ab07425e` | 1,139 / 1,140 | 99.91% | 1,139 | 100.00% | 420 |
| aihub-csharp | C# | `f874ab07425e` | — | — | — | — | — |
| ripgrep | Rust | `3e85c6c148fd` | — | — | — | — | — |
| flask | Python | `49943b5a9441` | 299 / 308 | 97.08% | 299 | 100.00% | 376 |
| fullrepo-cli | Rust, secondary | `b74c5b2bcf40` | — | — | — | — | — |

## Dynamic markers and throughput

| Project | Analyzer markers | Independent regex matches by form | Extract files/s | Extract MB/s | Link files/s | Link MB/s | Peak RSS MiB |
|---|---:|---|---:|---:|---:|---:|---:|
| lifehub-php | 733 | 50 (call user func 0, new variable 0, variable member 10, variable variable 40) | 11,468 | 60.83 | 3,451 | 18.31 | 68.19 |
| aihub-ts | 1 | 15 (bracket call 1, import call 14, nonliteral require 0) | 7,798 | 57.50 | 10,056 | 74.14 | 22.11 |
| aihub-csharp | 1 | 2 (activator 1, dynamic keyword 1, getmethod 0) | 8,565 | 55.61 | 5,310 | 34.47 | 73.88 |
| ripgrep | 0 | — | 3,696 | 70.04 | 1,235 | 23.41 | 18.42 |
| flask | 27 | 39 (getattr 21, importlib 18) | 9,342 | 66.55 | 9,198 | 65.52 | 10.59 |
| fullrepo-cli | 0 | — | 3,098 | 44.20 | 3,166 | 45.18 | 42.06 |

Timing sums only the individual release `extract` and `link` calls. MB is 1,000,000 source bytes. Peak RSS is the whole dump process, including file discovery, graph data and streaming JSON serialization, measured by macOS `wait4`. The C# rates and marker counts include only C# sources outside `web/` and `browser-runner/`. The C# RSS includes the whole snapshot, including eligible JS/TS.

Regex counts are raw source occurrences and can include literals, comments and non-call syntax. The JS `import(` count includes literal arguments, and Python `importlib` counts imports and metadata uses. The PHP analyzer also marks direct variable calls and computed includes. The two counts have different coverage and cannot be subtracted to estimate recall. Section 1 specifies no independent Rust dynamic patterns.

## File set

| Project | Git candidates | Files taken | Selected-language files | Git-ignored files | Git-ignored counts by top directory | Other file drops |
|---|---:|---:|---:|---:|---|---|
| lifehub-php | 2,685 | 2,675 | 2,212 | 17,550 | `vendor` 14,310, `.vcs` 2,848, `storage` 385, `(root)` 3, `bootstrap` 2, `.claude` 1, `database` 1 | binary 5, excluded directory 5 |
| aihub-ts | 277 | 270 | 233 | 57,543 | `node_modules` 54,343, `.next` 2,988, `public` 206, `(root)` 4, `test-results` 2 | binary 7 |
| aihub-csharp | 965 | 954 | 517 | 190,967 | `runner` 121,603, `web` 57,543, `tests` 8,846, `src` 1,960, `browser-runner` 994, `shared` 21 | binary 11 |
| ripgrep | 231 | 221 | 105 | 0 | — | binary 9, symlink 1 |
| flask | 236 | 231 | 83 | 0 | — | binary 5 |
| fullrepo-cli | 884 | 871 | 158 | 87,749 | `target` 87,749 | binary 13 |

Git candidates came from `git ls-files -z -co --exclude-standard`. Ignored counts are unique otherwise-untracked paths from `git ls-files -z --others --ignored --exclude-standard` under the input directory. The remaining filters remove VCS metadata directories, the benchmark directory exclusions, files over 1 MiB, and binary or non-regular entries. A NUL or invalid UTF-8 marks a binary file, matching the search classifier. For example, the ignored PHP `.vcs/` files are counted once under Git ignores. Taken file paths are saved in each graph dump. No dotenv contents are written to the artifacts.

## Manual review samples

| Project | Resolved | Candidate | Ambiguous | Dynamic | Recall files |
|---|---:|---:|---:|---:|---:|
| lifehub-php | 40 | 20 | 20 | 20 | 10 |
| aihub-ts | 40 | 20 | 20 | 1 | 10 |
| aihub-csharp | 40 | 20 | 20 | 1 | 10 |
| ripgrep | 40 | 20 | 20 | 0 | 10 |
| flask | 40 | 20 | 20 | 20 | 10 |
| fullrepo-cli | 40 | 20 | 20 | 0 | 10 |

Each project uses seed 42 and sorted source paths. Draws are without replacement and take all available rows when a bucket is smaller than its quota. Edges carry source and target declaration lines. Ambiguous and dynamic rows have a null target. The recall files include numbered-by-position source lines, all claimed cross-file symbol edges, and extracted references for comparison against a manual inventory. Potentially sensitive lines are redacted. No section 2 accuracy scores were computed. No analyzed file was truncated.

## Oracle scope and mismatches

The comparison matches import occurrences by source path, statement line and specifier, with the full imported names also matched in PHP. A match requires equality of the in-snapshot target path sets. An oracle row without an in-snapshot target contributes to the unresolvable count. That includes external, excluded and unsupported-by-oracle imports.

- PHP 8.4.26 tokenizes namespace-level `use` and reads Composer's generated classmap and PSR-4 arrays as data. Grouped names under the same namespace use one target set. Composer class loading supplies class targets. Function and const imports have no Composer class target. PHP includes are outside this oracle.
- TypeScript 5.9.3 uses `preProcessFile` and `resolveModuleName` with the project's tsconfig. The AST aligns multiline statement locations and supplies the resolution mode. The one extra exact is Next.js's `import "./globals.css"` at `src/app/layout.tsx:10`. FullRepo locates the stylesheet, which the TypeScript module oracle does not resolve. This is an oracle scope difference for bundler-resolved assets.
- Python 3.9.6 parses with `ast` and checks project-root and `src/` paths, including package initializers and namespace directories. Its path-only model cannot inspect runtime changes to `sys.path` or exports created by package code. FullRepo's nine extra exacts refer to `js_example` or `flaskr` in Flask's nested example projects. The builder uses nested `pyproject.toml` roots, which the prescribed oracle omits. These are scope differences. The Python and TS parses reported zero errors.
- C# and both Rust projects have no import oracle in section 1.

## Confirmed generic analyzer issues

The examples below use small synthetic names or public API names. The first five were observed in project outputs and checked against their source. They are individual defects, with no manual precision estimate inferred from them.

| Issue | Minimal example and observed behavior | Evidence |
|---|---|---|
| PHP builtin call yields an unrelated candidate | `round(1.2)` binds at runtime to PHP's builtin. A unique unrelated class method named `round` becomes a candidate. | LifeHub `app/Workers/Tasks/WorkerTasks.php:433`. Name-only fallback in [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L1020). |
| TS lexical binding is ignored | `new Promise(resolve => { resolve(1); })` receives a candidate edge to a different file's `resolve`. The call is to the callback parameter. | AiHub `src/lib/api/step-up.ts:63`. Name-only fallback in [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L1020). |
| TS named export list loses symbol resolution | `function Dialog() {} export { Dialog };` followed by `import { Dialog } from "./dialog"; Dialog();` gets an exact file link and a candidate symbol edge. The symbol is locally declared and explicitly exported. | AiHub `src/components/providers/SessionExpiredDialog.tsx:19` imports `DialogTitle`. Export flag is assigned in [js.rs](../../../../cli/crates/fullrepo-server/src/graph/lang/js.rs#L125), then used by [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L782). |
| C# unqualified method call yields an unrelated candidate | `class A { void Run() { Rows(); } void Rows() {} }` can link to another class's private `Rows`. The same-class method has a container, while the local lookup for this call checks the top-level container. | AiHub `src/Modules/Projects/AiHub.Modules.Projects/Runtime/TaskPreviews.cs:34`. Container selection in [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L874). |
| Rust qualified stdlib call yields an unrelated candidate | `std::env::current_dir()` falls through to an unrelated in-repo `current_dir` symbol when it is unique. | ripgrep `crates/ignore/src/dir.rs:1572`. Qualified fallback in [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L1020). |
| Python aliased dynamic import is missed | `import importlib as il; il.import_module(name)` emits no dynamic marker. The check requires the literal qualifier `importlib`. Flask also has unmarked dynamic module discovery via `importlib.util.find_spec(import_name)`. | Alias reproduced in a scratch fixture. Flask evidence at `src/flask/helpers.py:604`. Dynamic detection in [lang.rs](../../../../cli/crates/fullrepo-server/src/graph/lang.rs#L431). |
| Python file wins over a same-named package | With `pkg.py` and `pkg/__init__.py` in one directory, `import pkg` links to `pkg.py`. Python finds the regular package first on the same path entry. | Reproduced in a scratch fixture. Probe precedence in [python.rs](../../../../cli/crates/fullrepo-server/src/graph/lang/python.rs#L159). |

## Reproduce

Build from the repository root. Repeat the remaining commands for each project with `PROJECT`, `LANGUAGE` and `PREFIX` set. `PREFIX` is an output path outside the measured project.

```sh
export CARGO_TARGET_DIR=/Users/ismile/IdeaProjects/FullRepo/cli/target
cargo build --manifest-path cli/Cargo.toml --offline --release -p fullrepo-server --example graph_dump

# Capture only graph_dump's peak RSS. macOS reports bytes and Linux reports KiB.
python3 - "$CARGO_TARGET_DIR/release/examples/graph_dump" "$PROJECT" "$PREFIX" <<'PY'
import json, os, subprocess, sys
executable, project, prefix = sys.argv[1:]
with open(prefix + ".graph.json", "wb") as output:
    child = subprocess.Popen([executable, project], stdout=output)
    _, status, usage = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    if child.returncode:
        raise SystemExit(child.returncode)
with open(prefix + ".rss.json", "w") as output:
    json.dump({"peak_rss_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)}, output)
with open(prefix + ".graph.json") as source, open(prefix + ".taken.json", "w") as output:
    json.dump(json.load(source)["file_set"]["taken"], output)
PY
gzip -n "$PREFIX.graph.json"

# Run only the oracle for the selected language.
php -n benchmarks/graph/php_imports.php "$PROJECT" "$PREFIX.taken.json" > "$PREFIX.oracle.json"
node benchmarks/graph/ts_imports.mjs "$PROJECT" "$PROJECT/node_modules/typescript" "$PREFIX.taken.json" > "$PREFIX.oracle.json"
python3 benchmarks/graph/py_imports.py "$PROJECT" "$PREFIX.taken.json" > "$PREFIX.oracle.json"
gzip -n "$PREFIX.oracle.json"

python3 benchmarks/graph/compare.py "$PROJECT" "$LANGUAGE" "$PREFIX.graph.json.gz" \
  "$PREFIX.samples.jsonl" --rss "$PREFIX.rss.json" --oracle "$PREFIX.oracle.json.gz" \
  > "$PREFIX.metrics.json"
```

Use `php`, `js`, `python`, `rust` or `csharp` for `LANGUAGE`. Omit `--oracle` for C# and Rust. For C# add `--exclude-prefix web --exclude-prefix browser-runner`. The dump also accepts `--file-list` with newline- or NUL-delimited relative paths as an allowlist intersected with the standard discovery rules.
