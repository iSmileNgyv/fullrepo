# M5 section 4 benchmark tasks

Ground truth in `tasks.json` was built only from grep and reading source (no FullRepo analyzer/graph output).
Each entry: question, groundTruth (path, enclosingSymbol, line, kind), must_not_include (decoys), uncertain (dynamic), verification (greps).
Kind `definition` = the changed declaration itself. In ts-1 the `import` entries are optional (no edit needed).

- php-1 (LifeHub): `SupportRequesterProvider::resolve` gets a new parameter. 4 sites: interface, ProcuraX implementation, test fake, one dynamic call via `app($class)`. Trap: `SupportRequesters::resolve` (same name, other class, 9 callers in SupportChatController) must NOT be listed. Uncertain: config-string wiring.
- php-2 (LifeHub): `AiWalletService::topUp` gets a new parameter. 8 sites (definition, controller, 6 test calls). Trap: `AiBillingController::topUp` (same name, route target) is a decoy yet encloses a real call.
- ts-1 (aihub/web): `readSse` in `src/lib/api/sse.ts`. 3 call sites + definition. Trap: second `readSse` in `src/lib/realtime/sse.ts` with other signature and its own callers.
- rust-1 (ripgrep): `Matcher::find_candidate_line`. Default definition, blanket `&M` override, two overrides (regex, searcher testutil), 4 calls. Trap: pcre2 and matcher/tests impls inherit the default (no edit), but pcre2 test call needs it; unrelated globset `Candidate`.
- cs-1 (aihub C#): `IStepUpVerifier.CheckAsync`. Interface + 4 implementations (two distinct classes both named `TestStepUpVerifier`) + 2 calls in `StepUp.RequireAsync`. Decoys: `StartAndCheckAsync`, DI registrations.
