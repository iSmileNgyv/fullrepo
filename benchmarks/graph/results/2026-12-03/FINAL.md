# M5 — yekun nəticələr (2026-12-03)

Metod: `docs/AI-NATIVE-M5-BENCH.md`. Detallar: `accuracy.md`, `judging.md`, `perf.md`, `agent/`.
Fayl dəsti: git repo-larda `git ls-files -co --exclude-standard`, VCS qovluqları çıxarılıb (ilk run `.next/` və `.env`
daxil etdiyi üçün atıldı). Layihəyə xüsusi kod yoxdur; layihə yolları alətlərin parametridir.

## 1. Dəqiqlik

Import-lar (müstəqil oracle: PHP tokenizer + composer classmap, TS `ts.resolveModuleName`, Python `ast`):

| Layihə | precision | recall |
|---|---|---|
| PHP (LifeHub, 2295 fayl) | 100% | 100% |
| TS (aihub/web, 233) | 99.9% | 100% |
| Python (flask, 83) | 97.1% | 100% |
| Rust, C# | oracle yoxdur → əl ilə nümunə | |

İstinadlar, əl ilə qiymətləndirmə (522 sətir, seed 42):

| Layihə | resolved | candidate | ambiguous | dynamic | recall exact+resolved |
|---|---|---|---|---|---|
| PHP | 100% | 30% | 0% | 20% | 45% |
| TS | 100% | 80% | 0% | 1/1 | 25% |
| C# | 100% | 40% | 0% | 1/1 | 43% |
| Rust (ripgrep) | 100% | 20% | 15% | — | 25% |
| Python (flask) | 100% | 62.5% | 5% | 60% | 4% |
| Rust (FullRepo, sazlama layihəsi) | 100% | 85% | 0% | — | 53% |

Nəticə: default göstərilən əlaqələr (`exact`, `resolved`) dəqiqdir — false positive tapılmadı. Recall aşağıdır (4–54%).
Gizli səviyyələr (`candidate` 52.6%, `ambiguous` 3.4%, dinamik 42.9%) zəifdir; PHP dinamik işarələrinin 82%-i lokal closure
`$f()` çağırışıdır (həddən artıq). Səbəblər və təkliflər: `docs/AI-NATIVE-PLAN.md` → "M backlog".

## 2. Resurslar və sürət (release, macOS, disk-backed Postgres 17)

| Layihə | fayl | push | indeks | qraf hazır | qraf build | RSS pik / sabit | qraf (zstd) |
|---|---|---|---|---|---|---|---|
| PHP | 2295 | 1.3 s | 9.6 s | 12.6 s | 2.7 s | 117 / 12.5 MB | 0.94 MB |
| C# | 788 | 0.8 s | 4.4 s | 6.1 s | 0.6 s | 95 / 35 MB | 0.40 MB |
| TS | 233 | 0.5 s | 2.1 s | 2.6 s | 0.13 s | 55 / 31 MB | 0.10 MB |
| Rust ripgrep | 105 | 0.5 s | 2.5 s | 3.3 s | 0.30 s | 45 / 33 MB | 0.10 MB |
| Python flask | 83 | 0.5 s | 3.4 s | 3.4 s | 0.11 s | 35 / 21 MB | 0.08 MB |

- Disk (PHP): qraf facts 2.3 MB + snapshot 2.0 MB = search indeksinin (23.6 MB) ~18%-i.
- Qraf sorğuları warm p95 < 13 ms (JWT). PAT ilə hər sorğuya ~70 ms əlavə olunur (bcrypt) → J3.
- Oflayn analiz sürəti: extract 3–11k fayl/s, link 1.2–10k fayl/s.
- Incremental (PHP, son 30 commit replay): push p50 0.5 s; qraf build p50 0.7 s; **incremental == full: eyni** (düzəlişdən
  sonra, iki replay). Relink həddən çoxdur (~2082/2295) və 30 build-dən 11-i ata qrafdan qurulur → backlog.
- SIGTERM: J1-dən sonra server < 0.05 s-də dayanır; J1-dən əvvəlki binary DB itəndə dayanmadı (iki dəfə SIGKILL lazım oldu).

## 3. AI agent: Smart Search vs Smart Search + Graph

`claude -p`, model sonnet, effort medium, eyni prompt, `--max-budget-usd 1.5`, yalnız FullRepo MCP, boş qovluq. 5 task × 2 rejim
× 1 run (sahibin qərarı ilə 10 run; 11-ci run hesaba alınmayıb). Düzgün cavab FullRepo-dan asılı olmayaraq grep/oxuma ilə
hazırlanıb. Qiymətləndirmə: path + sətir ±2; dəyişən tərifin özü və import sətirləri məcburi deyil.
Düzəliş: rust-1-in düzgün cavabında `lib.rs:1377` (override içində yönləndirici çağırış) yox idi — hər iki rejimdəki agentlər
tapdı; siyahı düzəldildi və hər iki rejim yenidən qiymətləndirildi.

| Rejim | uğurlu | false positive | recall | tool çağırışı | oxunan bayt | output token | cache read / write | xərc | müddət |
|---|---|---|---|---|---|---|---|---|---|
| Search | 4/5 | 1 | 100% | 19 | 51 297 | 7 184 | 85 440 / 42 397 | $0.259 | 54.8 s |
| Search + Graph | 5/5 | 0 | 100% | 21 | 45 483 | 7 518 | 91 642 / 39 827 | $0.253 | 57.0 s |

Task-lar üzrə:
| Task | Search | Graph | Qeyd |
|---|---|---|---|
| php-1 interface + dinamik çağırış | ✓ 18.3 KB, $0.072 | ✓ 10.7 KB, $0.054 | qraf: −42% bayt |
| php-2 eyniadlı metod tələsi | ✗ 1 FP (HTTP testi), 6.4 KB | ✓ 6.9 KB | `find_references` tələdən qorudu |
| ts-1 eyniadlı funksiya tələsi | ✓ 6 çağırış, 11.3 KB, $0.055 | ✓ 2 çağırış, 6.5 KB, $0.034 | qraf: −43% bayt, −37% xərc |
| rust-1 trait default + override-lar | ✓ 1 çağırış, 2.9 KB, $0.034 | ✓ 5 çağırış, 7.2 KB, $0.055 | **qraf fayda vermədi**: agent qraf tool-u çağırmadı, daha çox oxudu |
| cs-1 interface, iki eyniadlı class | ✓ 12.2 KB, $0.053 | ✓ 14.2 KB, $0.063 | **qraf fayda vermədi**: `find_references`-dən sonra yenə `read_file`, +16% bayt |

Yanlış istiqamətləndirmə (qrafın səhv cavaba apardığı) hal müşahidə olunmadı. Məhdudiyyət: hər hüceyrədə 1 run — fərqlər
statistik əhəmiyyətli deyil; ümumi xərc demək olar eynidir ($0.259 vs $0.253), fayda task-dan asılıdır.

## 4. M4 (web) — real brauzer yoxlaması
Headless Chromium (Playwright), bench serverdə real data: fayl görünüşü Dependencies (PHP, TS), Map tab, PR Impact
(65 dəyişən fayl). Hamısı render olundu, console/HTTP xətası yoxdur; TS `readSse` "Used by" siyahısı ts-1 düzgün cavabı ilə
eynidir. Qeyd: Impact paneli çox dəyişikliklə uzun siyahıdır → backlog.

## 5. Testlər (main, 2026-12-03)
Workspace 508 keçdi / 0 düşdü (2 ignored), J1 stability 5/5, graph_map 16/16, contract 233/233, clippy təmiz.
