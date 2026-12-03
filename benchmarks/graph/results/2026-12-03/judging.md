# M5 section 2 · Manual judging · 2026-12-03

Reviewer: Claude (reading project sources, read-only). Inputs: `<project>.samples.jsonl`, `*.graph.json.gz`, `accuracy.md`.
Per-row verdicts: `judging.jsonl` (project, category, path, line, verdict, reason; 522 rows).

## Method

- `resolved` / `candidate`: correct only if the reference at path:line really refers to that exact target symbol (imports, `use`
  statements, namespaces, receivers, inheritance, lexical scope, std/prelude vs. in-repo names were checked in the source).
  The `resolved` rows were checked mostly through the file's import/namespace context plus the target's container
  (C#: qualifier vs. declaring class; Rust: `use`/glob/module path; Python: absolute/relative import and re-exports).
- `ambiguous`: correct only if the name has several plausible in-repo definitions that cannot be chosen statically.
  `dynamic`: correct only if the call/import/instantiation target is computed at runtime.
- `unclear`: reported separately, excluded from precision = correct / (correct + wrong).
- Recall: 10 `recall_file` files per project. Truth = cross-file references to project-defined symbols, counted as one unit per
  (name, enclosing symbol), because the analyzer deduplicates references per enclosing symbol. Found = a `recall_edge` row in the
  same enclosing symbol pointing at the unit's file. TS, Python, Rust: inventory built from the file's `use`/`import`
  statements that link to in-repo files, then every code occurrence (strings, comments, import lines removed). C#: tokens that
  are project type names declared in other files (member-access / declaration-name positions removed). PHP: read by hand (only
  2 of 10 files contain any cross-file project reference). This inventory is a lower bound of the true set for Rust/C#/PHP
  (glob imports, same-namespace/same-module references without import are not enumerated), and has a little noise from names
  that collide with enum variants/properties. "Adjusted" adds the edges the analyzer produced that no inventory unit matched
  (resolved ones only) to both numerator and denominator.

## Precision (per project and confidence)

| Project | resolved | candidate | ambiguous | dynamic |
|---|---|---|---|---|
| lifehub-php | 40/40 = 100% | 6/20 = 30.0% | 0/20 = 0% | 4/20 = 20.0% |
| aihub-ts | 40/40 = 100% | 16/20 = 80.0% | 0/20 = 0% | 1/1 |
| aihub-csharp | 40/40 = 100% | 8/20 = 40.0% | 0/20 = 0% | 1/1 |
| ripgrep | 40/40 = 100% | 4/20 = 20.0% | 3/20 = 15.0% | n/a (0 markers) |
| flask | 40/40 = 100% | 10/16 = 62.5% (4 unclear) | 1/19 = 5.3% (1 unclear) | 12/20 = 60.0% |
| fullrepo-cli (secondary) | 40/40 = 100% | 17/20 = 85.0% | 0/20 = 0% | n/a (0 markers) |
| all six | 240/240 = 100% | 61/116 = 52.6% (4 unclear) | 4/119 = 3.4% (1 unclear) | 18/42 = 42.9% |

Notes: unclear = 4 pytest fixture calls (`purge_module("x")` bound to the fixture function instead of the returned closure) and 1
`self.create_app()` instance-attribute callable. 40 resolved rows per project means a 95% lower confidence bound of about 91%
per project, so "100%" is a sample result, not a guarantee.

## Recall (10 files per project)

| Project | files with cross-file refs | truth units | resolved found | recall exact+resolved | + candidate | adjusted (resolved) |
|---|---:|---:|---:|---:|---:|---:|
| lifehub-php (manual) | 2 of 10 | 11 | 5 | 45.5% | 45.5% (the 2 candidate edges are false positives) | 45.5% |
| aihub-ts | 7 of 10 | 220 | 56 | 25.5% | 34.1% (75/220) | 25.5% |
| aihub-csharp | 10 of 10 | 224 | 97 | 43.3% | 43.3% | 45.3% (+8 resolved edges outside the inventory) |
| ripgrep | 7 of 10 | 174 | 44 | 25.3% | 25.9% | 28.6% (+8) |
| flask | 8 of 10 | 50 | 2 | 4.0% | 10.0% | 5.9% (+1) |
| fullrepo-cli | 8 of 10 | 197 | 105 | 53.3% | 54.3% | 59.3% (+29) |

Candidate edges add little recall and, per the precision table, are often wrong, so they are not a reliable gain.
Several of the 10 files are migrations, enum/model files or test glue with no project-internal references.

## False-positive patterns (generic analyzer issues)

1. **Name-only fallback binds std/builtin/global names to unrelated in-repo symbols** (most candidate errors).
   `config('x')`, `app(Foo::class)`, `abort(404)`, `round(1.2)` in PHP bind to unrelated methods named alike; Python builtin
   `open(path)` binds to `FlaskClient.open`; Rust `std::env::current_dir()`, `std::fmt::Result`, `Arc<std::io::Error>`, prelude
   `Result<T, E>`; C# `new List<string>()` binds to an in-repo method `List(...)`. A qualified path rooted in std/an external crate
   or a type that is never declared in the project must never fall back to a name match.
2. **Lexical scope ignored.** Parameters, closures, loop variables and destructured props are matched to same-named functions
   elsewhere: `new Promise(resolve => resolve(1))`; `function P({ pick }) { pick() }`; Python `for decorator in xs: decorator(v)`,
   keyword-only parameter `loads` called as `loads(v)`; Rust `get: impl Fn(&M) -> R` then `get(&m)`; test-local helper
   functions/closures (`let search = |q| ...; search(q)`) reported as ambiguous or bound to a helper in another file.
3. **Own class / same file not preferred for unqualified and `self.` calls.** C# `class A { void Run() { Rows(); } IQueryable Rows() {} }`
   links to another class's private `Rows`; 20 of 20 sampled C# ambiguous rows have the method declared in the same class/file.
   Rust `self.is_stdin()` binds to a method of another type although the same file defines it; PHP `self::LIMIT` binds to another
   class's private const although the same file declares it; Python `self.get_cookie_name()` binds to a subclass override in a
   test file. Inheritance is handled only sometimes (protected static from a base class was linked correctly).
4. **Declarations and patterns treated as references.** Rust enum variant declarations/patterns (`Match(&'a Info)`, `File(PathBuf)`,
   `PCRE2(ref m)`, `Error(usize)`) and generic parameters (`path: P`) are bound to unrelated structs of the same name; TS
   object-literal method shorthand `refresh(kind) {}` and C# local-function declarations are reported as ambiguous calls.
5. **Ambiguity reported although imports or qualifiers decide the binding.** Python `from flask import Flask` where
   `flask/__init__.py` has `from .app import Flask as Flask` (package re-export alias not followed; 14 of the 20 Python ambiguous
   rows, all `Flask`/`Blueprint`); Rust `use crate::pathutil::{normalize_path}`, `use common::*` + `run(...)`, fully qualified
   `grep::printer::Stats`, `HyperlinkPath::from_path`; external-crate paths such as `fnv::HashMap::default()` and
   `std::fs::write` counted as ambiguity with unrelated in-repo `default`/`write`; PHP/Laravel `response()->json()`, `collect()`,
   `trim()`, `Model::query()` (global helpers or inherited vendor methods with a known receiver).
6. **Dynamic markers over-report.** PHP: 698 of the 733 markers are `variable call`; 574 (82%) of them call a closure bound in the same
   function (`$label = fn(...) => ...; $label('x')`), 43 call captured closures, only about 68 call a `callable` parameter, which
   is real dynamic dispatch. The regex-vs-analyzer gap (50 vs 733) is therefore not under-reporting of the regex forms: the analyzer
   counts a form that the regex list never included (`$fn(...)`), and those hits are mostly statically resolvable.
   Python: `getattr(obj, "literal", default)` is marked dynamic in 8 of the 20 sampled markers and is a constant attribute
   probe, not a dispatch (`getattr(x, name)`, `setattr`, `exec`, `eval`, `__import__` were correctly marked).
7. **Fixture/injection by name** (pytest `def test(purge_module): purge_module("x")`) is bound to the fixture function; the call
   really targets the closure it returns. Not decidable statically, so should be `ambiguous`/`dynamic`, not `candidate`.
8. **Confidence understated for re-exports.** `pub(crate) use context::{pull_opened}`, `pub use idp::{mint}` and
   `use common::*` helpers were linked to the right target but only as `candidate` (this is why fullrepo-cli candidate
   precision is 85%).

## False-negative patterns (recall)

1. **TSX: JSX elements with attributes or self-closing are not extracted.** Only a bare `<Name>` is caught (through the
   generic-annotation rule `Name<...>`, `lang.rs` `"<"` context with next token `>` or `,`). Example: `<Button variant="x" onClick={f}>`,
   `<QueryNotice query={q} />`, `<Card className="...">` produce no reference. About 56% of all missed TS units are JSX.
2. **Value references to imported constants/objects are not extracted** (only calls, `new`, type annotations, `extends`/`implements`):
   TS `P.tasksCreate`, `$api.useQuery(...)`, `fetchClient.POST(...)` (member call whose receiver is the import); Python
   `request.form`, `current_app.config`, `session[...]` (module-level proxies imported from a sibling module), `ft.ResponseReturnValue`
   (module alias in an annotation); C# `ServiceKinds.App`, `HookOutcome.Allowed` (static class/enum member access in an expression);
   Rust constants such as `MAX_LOOK_AHEAD`, and `Type::CONST`.
3. **Parameter and field type positions are missed.** PHP `function update(Request $r, Reason $reason): JsonResponse` yields only the
   return type (parameter type hints missing, also `fn (Reason $row) =>`); Rust `cfg: &RemoteConfig`, `caps: &mut M::Captures`;
   C# primary-constructor parameters and minimal-API lambda parameters (`async (ResourceLibrary library, ICurrentTenant t) => ...`),
   `record X(string Y, Reason Z)`, `typeof(X)` in attributes; Python `-> Response` return annotations in a module that
   imported the class through a package re-export.
4. **Trait/mixin members.** PHP `use ReferenceCrud;` inside a class body is not extracted and `$this->search()` /
   `$this->page()` implemented by the trait are reported ambiguous (40 and 6 definitions).
5. **Package re-exports not followed (Python).** `from flask import Flask` gives an ambiguous/no edge; this alone accounts for
   most of the 4% Flask recall (`Flask`, `Blueprint`, `Response` used in tests and examples).
6. **Imported project items with no edge although the reference was extracted** (silent drop, cause not investigated):
   Rust `-> ApiError` / `-> Result<()>` where both are imported from `crate::error` (`queue.rs:128,634`, `tags.rs:28-158`);
   imported function calls like `lock(&mut tx, repo.id)`; `Type::new(...)` constructor calls (`ApiError::new(404, ...)` creates no
   reference; the type is covered only when it also appears in a signature).
7. **Dynamic marker gaps.** PHP `$$name` and `$obj->$method()` (50 regex hits) never appear among the PHP marker reasons
   (only `variable call` and `include(expr)` occur), and `call_user_func`-style forms have 0 hits in both. Python aliased
   `importlib` is known from `accuracy.md`.

## Per-row evidence

See `judging.jsonl`. Counts by verdict: resolved 240 correct; candidate 61 correct, 55 wrong, 4 unclear; ambiguous 4 correct,
115 wrong, 1 unclear; dynamic 18 correct, 24 wrong (PHP 16 and Flask 8; none unclear).
