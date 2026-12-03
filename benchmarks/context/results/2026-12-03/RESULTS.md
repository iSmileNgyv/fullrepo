# N7 — Incremental AI context: məqsədyönlü ölçmə (2026-12-03)

Harness: `cli/crates/fullrepo-server/tests/context_bench.rs` (`#[ignore]`, əl ilə):
`cargo test -p fullrepo-server --test context_bench -- --ignored --nocapture`. Uzun benchmark deyil (~2 dəq), LLM işlətmir.

**Ssenari.** Real tarixçə: FullRepo-nun öz server mənbəyi (`cli/crates/fullrepo-server/src/**/*.rs`, 61 fayl, ~1.0 MB) iki commit-də
test serverinə push olunur. Sessiya 1-də agent bütün faylları `read_file` ilə oxuyub hash-ləri və commit-i saxlayıb.
Sessiya 2 (yeni commit) üç üsulla müqayisə olunur; bayt = agentin gördüyü MCP mətni (`content[0].text`), token ≈ bayt / 4.

| Commit-lər | Fayl | Dəyişən (git) | Dəyişən (FullRepo) | Tam yenidən oxuma: çağırış / bayt | `knownHash`: çağırış / bayt | `get_changes_since` + aralıqlar: çağırış / bayt | Dəyişən sətirlərin oxunan aralıqlara düşməsi |
|---|---|---|---|---|---|---|---|
| 645e81d..82c2d1a (kiçik delta) | 61 | 6 | 6 | 61 / 1 044 082 | 61 / 149 871 (−86%) | 11 / 46 339 (−96%) | 100% (156/156) |
| 977150c..105e517 (böyük delta, M5) | 61 | 16 | 16 | 61 / 1 044 082 | 61 / 368 613 (−65%) | 62 / 130 485 (−87%) | 92% (695/756) |

**Düzgünlük.** Hər iki halda FullRepo-nun dəyişən fayl siyahısı git-in siyahısı ilə tam eynidir (test bunu yoxlayır).
`knownHash` üsulu tam dəqiqdir (dəyişən fayl bütöv oxunur). Delta üsulunda agent yalnız dəyişən/əlavə olunan simvolların
aralığını oxuyur: böyük deltada dəyişən sətirlərin 8%-i (61 sətir) heç bir simvolun içində deyil (import-lar, `use`, top-level
sabitlər) və oxunmur. Belə fayllar cavabda `linesAdded`/`linesRemoved` ilə görünür; tam əminlik lazımdırsa agent həmin fayl
üçün `knownHash` və ya `compare` istifadə edə bilər. Bu seçim agentindir.

**Nəticə.** Ən ucuz və tam dəqiq yol `read_file` + `knownHash`dir (−65..86% bayt); `get_changes_since` + simvol aralıqları
−87..96% bayt verir, top-level dəyişikliklərin bir hissəsini əhatə etmir. Server heç bir agent vəziyyəti saxlamır.

Qeyd (ölçmədən sonra): symbol hash-i daxili girintini saxlayacaq şəkildə dəqiqləşdirildi və `get_changes_since` cavabına
`outsideSymbols` (simvola düşməyən dəyişən aralıqlar) əlavə olundu; yuxarıdakı 8%-lik boşluğu agent artıq görür. Ölçmə
təkrarlanmadı (sahibin qərarı).

Ölçülməyənlər: LLM agentinin real task-da qərar keyfiyyəti (M5 agent benchmark-ı kimi); bu mərhələdə tələb olunmadı.
