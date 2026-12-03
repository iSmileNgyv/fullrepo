# M + N — Repository Map / Dependency Graph və Incremental AI Context (plan, kod yoxdur)

Status: **təsdiqləndi** (2026-12-03), qərarlar aşağıda "Sahibin qərarları" bölməsindədir. Təsdiqdən sonra hər mərhələ üçün ayrıca müqavilə yazılır
(`AI-NATIVE-M-CONTRACT.md`, `AI-NATIVE-N-CONTRACT.md`).

Əsas məqsəd: minimum token, yüksək dəqiqlik, aşağı resurs. FullRepo AI işlətmir, xarici servis/model tələb etmir,
heç bir müştəri hardcode olunmur (bölmə 3, qərar 8).

## 0. Mövcud olan və təkrar yazılmayacaq

| Var | Harada | M/N-də necə istifadə olunur |
|---|---|---|
| Blob üzrə mətn indeksi (`fullrepo_search_blobs.content`) | H1, `src/search.rs` | M faylı storage-dan yenidən oxumur, mətni buradan götürür |
| Blob üzrə symbol-lar (regex, bütün dillərin birləşməsi, path dili sorğuda yoxlanır) | H2, `src/search/symbols.rs` | M eyni dil cədvəlini genişləndirir; H cədvəli dəyişmir |
| Fon indeksatoru (blob bir dəfə analiz olunur) | `index_pending_batch` | M ikinci keçid kimi eyni loop-a qoşulur. Blob content-addressed olduğuna görə **dəyişməyən fayl heç vaxt yenidən analiz olunmur** — incremental bunun üstündədir |
| Commit snapshot cache (path → hash, weighted LRU) | H, `SnapshotCache` | M qraf build-i və N freshness yoxlaması snapshot-u buradan alır |
| `compare` / diff, `line_merge::line_changes` | `diff.rs` | Commit-lər arası dəyişən fayllar, delta |
| Docs path bağlama → `outdated` | D | Qalır. N onu əvəz etmir, delta cavabına daxil edir |
| Findings fingerprint + `needs_recheck` + reporters/confirm | C | N context entry-lərində eyni model (dublikat yox, təsdiq, silmə yox) |
| `visible()`, audit, MCP reyestri + daxili dispatch | H, A, B | Bütün yeni endpoint-lər eyni yoldan |
| Automations (K) | K3 server konteksti | N-dən sonra run konteksti `sinceCommit` alır → yalnız delta review |

Nə **yoxdur** (M/N-in yazacağı): import/call/extends əlaqələri, symbol-un bitmə sətri, fayllar arası qraf,
impact analizi, AI-nin istifadə etdiyi biliyin hash-lərlə mənbəyə bağlanması, "X commit-dən bəri nə dəyişdi" toplu cavabı.

---

## M — Repository Map & Code Dependency Graph

### M arxitekturası — iki qat

**Qat 1: blob faktları (dəyişməz, commit-dən asılı deyil).** Hər text blob üçün bir dəfə çıxarılır:
- symbol-lar **aralıqla** (`line`..`endLine`), export/public işarəsi;
- import-lar: xam spesifikator (`./a`, `crate::x::y`, `os.path`, `"x.h"`), import olunan adlar, sətir;
- istinadlar: çağırılan / istifadə olunan identifikatorlar (`foo(`, `X::new`, `extends Base`, `implements I`),
  hansı symbol-un içində olduğu, sətir;
- dinamik işarələr: `import(expr)`, `require(var)`, `getattr`, `obj[name](...)`, reflection — **əlaqə kimi yox**,
  `dynamic` qeydi kimi.

Saxlama: `fullrepo_graph_blobs (blob_id PK, extractor_version, status, facts bytea)` — bir blob = bir sətir,
kompakt binary format (sətir-başına-ref cədvəli PostgreSQL-də ~40 B overhead verərdi, faktlar SQL ilə sorğulanmır).
TOAST sıxışdırması avtomatikdir, yeni asılılıq yoxdur. `extractor_version` artanda köhnə faktlar fonda yenidən
çıxarılır (H-in cədvəlinə toxunmadan).

**Qat 2: commit qrafı (tree-dən asılıdır).** Import-un hara getdiyi fayl ağacından asılıdır, ona görə resolve
commit səviyyəsində olur:
- **Tam build** yalnız bir dəfə (repo-nun ilk qrafı): snapshot + blob faktları → qraf.
- **Incremental build** (adi hal): ən yaxın saxlanmış ata commit-in qrafı + `compare` delta-sı. Yenidən resolve
  olunur yalnız: dəyişən/əlavə olunan fayllar; silinən fayla göstərən import-lar; əvvəl resolve olunmayan və indi
  hədəfi yaranmış spesifikatorlar; dəyişən faylların symbol adlarına istinad edən fayllar; config faylı
  (`tsconfig.json` paths, `go.mod`, `Cargo.toml` workspace, `package.json`) dəyişibsə — həmin config-in əhatəsi.
- Saxlama: `fullrepo_graph_snapshots (repository_id, commit_id, version, data bytea, built_from, stats jsonb, built_at)`.
  Avtomatik: default branch tip-i (push-dan sonra, fonda, push-u bloklamadan). Digər ref-lər: ilk sorğuda.
  Repo başına limit `fullrepo.graph.max-stored-per-repo` (default 8), köhnələr GC olunur.
- RAM: deserialize olunmuş qraflar üçün weighted LRU (SnapshotCache modeli; `max-bytes` default 64 MiB,
  `max-entries` 8). İcazə hər sorğuda yoxlanır, cache-də icazə yoxdur.

### Dəqiqlik — əlaqə səviyyələri (məcburi)

Hər əlaqənin `confidence`-i var, cavabda həmişə görünür:

| Səviyyə | Nə deməkdir | Default cavabda |
|---|---|---|
| `exact` | statik import, hədəf fayl ağacda tapıldı | bəli |
| `resolved` | ad açıq şəkildə həmin fayldan import olunub və orada təyin olunub (`import {foo} from './a'`, `use crate::a::foo`, `from a import foo`) | bəli |
| `candidate` | ad repo-da **tək** yerdə təyin olunub, amma import ilə bağlanmayıb (eyni package, `obj.foo()` metodu) | yalnız `include=candidates` |
| `ambiguous` | ad bir neçə yerdə təyin olunub | əlaqə yox; `ambiguous: {name, definitions: N}` |
| `external` | paket / stdlib (`react`, `serde`, `os`) | ayrıca siyahı, qraf əlaqəsi yox |
| `unresolved` | statik spesifikator, hədəf tapılmadı | ayrıca siyahı |
| `dynamic` | runtime-da müəyyən olunur | yalnız `{path, line, reason}` qeydi |

Qayda: `candidate`/`ambiguous`/`dynamic` heç vaxt "dəqiq əlaqə" kimi göstərilmir; impact-də ayrıca hissədə gəlir.
Hər cavabda `coverage`: indekslənmiş / gözləyən / dəstəklənməyən dil faylları, `extractor_version`, qrafın
`built_from` commit-i. Dəstəklənməyən dildə fayl "əlaqəsi yoxdur" yox, "analiz olunmayıb" kimi göstərilir.

### Parser seçimi (sahibin qərarı lazımdır)

- **Tövsiyə: öz yüngül lexer-imiz** (dil ailəsi üzrə: şərh/string/template-i silmək + mötərizə dərinliyi, Python üçün
  indent). Symbol aralıqları, import-lar, `ad(` çağırışları üçün yetərlidir. Yeni C asılılığı yoxdur, binary böyümür,
  H-in "tree-sitter yox" qərarı ilə uyğundur. Mənfisi: makro, generic və mürəkkəb sintaksisdə bəzi istinadlar
  `candidate` səviyyəsində qalır — bu dürüst göstərilir.
- Alternativ: tree-sitter. Dəqiqlik daha yüksəkdir, amma hər qrammatika C kodu + 0.5–3 MB binary, build vaxtı artır.
  Lazım olsa sonra dil-dil əlavə oluna bilər (qat 1 formatı dəyişmir, yalnız `extractor_version`).

Dillər, ilk dalğa: **TypeScript/JavaScript, Rust, Python**. İkinci dalğa: Go, Java/Kotlin, PHP, C#. C/C++ yalnız
`#include "..."` (sistem include-ları `external`). Qalan dillər: yalnız H symbol-ları, `coverage`-də "imports: unsupported".

### M sorğuları (REST, `read` icazəsi)

Hamısı `ref?` qəbul edir (default branch), cavab kompaktdır: path-lar bir dəfə, sətir nömrələri, snippet yox,
`limit` + `truncated: {total, shown}`.

| Endpoint | Nə qaytarır |
|---|---|
| `GET /graph/map?ref&path&depth` | Repository xəritəsi: qovluq ağacı (depth ilə), hər qovluqda fayl sayı, dillər, əsas export olunan symbol-lar (limit), qovluqlar arası asılılıq sayları, entry point-lər (`main`, `index`, `lib.rs`, `__main__`) |
| `GET /graph/file?ref&path` | Fayl: symbol-lar aralıqla, import-lar (resolved / external / unresolved / dynamic), bu faylı istifadə edənlər (dependents) |
| `GET /graph/symbol?ref&path&name` | Symbol-un təyini (aralıq) və istinadlar `confidence` üzrə qruplaşdırılıb |
| `GET /graph/impact?ref&paths=…` / `&symbol=path#name` / `&base&head` | Təsirlənə biləcək kod: reverse BFS (`depth` default 2, max 5), məsafə + səbəb zənciri (`a.ts:foo ← b.ts:bar ← c.ts`), confidence üzrə ayrılmış; `base&head` rejimində dəyişən sətirlərdən dəyişən symbol-lar tapılır (`line_changes` + symbol aralıqları), impact symbol səviyyəsindən başlayır |
| `GET /graph/status?ref` | Coverage, build vəziyyəti (`ready` / `building` / `pending_index`), ölçülər |

Qraf hazır deyilsə cavab 200 + `status: "building"` + mövcud olan qismən nəticə yox (yarımçıq qraf dəqiq kimi
göstərilmir). Sorğu `statement_timeout` / CPU limiti H kimi.

### M MCP tool-ları (4, read-only)

| Tool | Parametrlər |
|---|---|
| `get_repo_map` | `repo`, `ref?`, `path?`, `depth?` |
| `get_dependencies` | `repo`, `path`, `ref?`, `direction?` (`imports`, `dependents`, `both`) |
| `find_references` | `repo`, `path`, `symbol`, `ref?`, `includeCandidates?` |
| `get_impact` | `repo`, `ref?`, `paths?` / `symbol?` / `base?`+`head?`, `depth?`, `includeCandidates?` |

`get_file_outline` dəyişmir (H). MCP təlimatına strategiya: "repo-nu oxuma; `get_repo_map` → `get_impact` /
`get_dependencies` → yalnız lazım olan sətir aralığını `read_file` ilə".

### Web (minimal)
- Fayl görünüşündə "Dependencies / Used by" paneli (Outline-ın yanında).
- PR səhifəsində "Impact" paneli (`base&head`): dəyişən symbol-lar → təsirlənən fayllar, confidence nişanları.
- Repo-da "Map" tab-ı (qovluq ağacı + qovluqlar arası asılılıq sayları, cədvəl formasında; qrafik vizualizasiya yox).

---

## N — Incremental AI Context

### Problem
AI hər task-da repo-nu yenidən oxuyur və öz çıxardığı nəticələri (fayl/modul xülasəsi, "bu funksiya nə edir",
arxitektura qeydləri) itirir. Docs (D) insan üçün səhifələrdir, minlərlə fayl xülasəsi üçün uyğun deyil və path
pattern-ə bağlanır (kobud). N lazım olan: **hash-lərə bağlı, maşın üçün kiçik bilik vahidləri** + "nə dəyişib" cavabı.

### N1 — Context entry
`fullrepo_context_entries`: `id, repository_id, scope (repo|dir|file|symbol), path, symbol, key (məs. summary,
invariants, api, notes — sərbəst, 1–64), content (max 4 KB, konfiqurasiya), created_by (server doldurur: user,
actor_kind, agent), created_at, status (active|superseded|rejected), status_reason`.
`fullrepo_context_sources`: `entry_id, path, blob_hash, symbol?, range_hash?` — entry hansı məzmuna əsaslanıb.
`range_hash` = symbol aralığının normallaşdırılmış mətninin hash-i (M qat 1-dən) — eyni fayldakı başqa
funksiya dəyişəndə entry köhnəlmir.
- Dublikat yox: `(repo, scope, path, symbol, key)` üzrə yeni yazı köhnəni `superseded` edir (versiya kimi),
  eyni məzmunu ikinci agent yazanda → təsdiqləyən əlavə olunur (findings modeli).
- Silmə yox; insan `rejected` edə bilər (səbəb məcburi). Yazma `write_enabled` + `push` tələb edir.
- Mənbələri AI deyir, amma **hash-ləri server özü doldurur** (verilən ref-in snapshot-undan) — AI-yə güvənilmir.

### N2 — Freshness (lazy, ref-ə görə)
Entry `ref` R üçün **fresh** = bütün mənbələrin hash-i R-in snapshot-unda eynidir (symbol mənbəyində `range_hash`).
Hesablama sorğu zamanı, snapshot cache-dən O(mənbə sayı) — push hook-u, fon işi, əlavə RAM yoxdur, və hər branch üçün
avtomatik düzgündür. Rename: eyni blob hash başqa path-dadırsa fresh qalır, cavabda yeni path göstərilir.
Statuslar cavabda: `fresh`, `stale` (hansı mənbə dəyişib), `confirmed` (fresh + insan/ikinci agent təsdiqi).

### N3 — "Nə dəyişib" (delta)
- `read_file` + `knownHash`: hash eynidirsə `{"unchanged": true, "hash"}` qaytarır, mətn yox. `read_file` cavabına
  `hash` əlavə olunur. Ən ucuz və ən böyük token qənaəti.
- `GET /context/changes?since=<commit>&ref&paths?`: bir cavabda — dəyişən fayllar (status + sətir sayı, patch yox),
  dəyişən symbol-lar (M), impact (M, `exact`/`resolved`), köhnəlmiş context entry-lər, yeni / `needs_recheck`
  findings, `outdated` docs, dəyişən qaydalar (E), `asOf` commit. Stateless: kursoru müştəri saxlayır
  (`asOf` növbəti çağırışda `since` olur). Server tərəfində "agent checkpoint" yoxdur (sonra lazım olsa əlavə olunar).

### N4 — Task konteksti (budget ilə)
`GET /context?ref&paths=…|taskRef=…&budget=<chars>`: task-a aid minimal paket — project context (yalnız başlıqlar +
qısa hissə), verilən path-lar və onların 1 addım asılılıqları üçün fresh/confirmed entry-lər, stale entry-lərin
yalnız siyahısı (məzmun yox), outline-lar, bu path-lara aid qaydalar və açıq findings. Sıralama: confirmed > fresh >
məsafə; `budget` aşılanda kəsilir və `truncated` göstərilir. `taskRef` verilibsə path-lar task token-in scope-undan
və task branch-ının dəyişən fayllarından (F) götürülür.

### N5 — MCP tool-ları (4)
| Tool | Parametrlər | İcazə |
|---|---|---|
| `get_context` | `repo`, `ref?`, `paths?`, `taskRef?`, `budget?` | read |
| `get_changes_since` | `repo`, `since`, `ref?`, `paths?` | read |
| `write_context` | `repo`, `ref`, `scope`, `path?`, `symbol?`, `key`, `content`, `sources` | push, write_enabled |
| `confirm_context` | `repo`, `id` | push, write_enabled |

`read_file`-ə `knownHash` parametri əlavə olunur (yeni tool deyil). MCP təlimatı: "işə `get_context` ilə başla;
əvvəlki sessiyanın `asOf`-u varsa `get_changes_since`; yalnız stale/çatışmayan hissəni oxu; nəticəni `write_context`
ilə saxla".

### N6 — Web (minimal)
Fayl görünüşündə "AI context" (entry-lər, fresh/stale/confirmed, reject). Repo-da "Context cache" siyahısı
(filtr: stale, agent, path).

### N + K
Automation run konteksti (K3) əvvəlki uğurlu run-un commit-ini `sinceCommit` kimi verir → review agenti yalnız
`get_changes_since` ilə işləyir.

---

## Storage, RAM, performance təxminləri

| Hissə | Disk | RAM | CPU |
|---|---|---|---|
| M qat 1 (blob faktları) | blob başına ~1–3 KB (TOAST sıxışdırılmış); H indeksinin ~10–30%-i | yox (fonda, batch) | blob başına bir lexer keçidi, H regex-i ilə müqayisəli; `spawn_blocking` |
| M qat 2 (qraf snapshot-ları) | 50k fayl / ~300k əlaqə ≈ 2–5 MB bir commit üçün; repo başına ≤ 8 | LRU default 64 MiB (prod-dakı kiçik repolar üçün bir neçə MB) | incremental build: dəyişən fayl + təsirlənən ad sayı ilə mütənasib; tam build yalnız bir dəfə |
| N entry-lər | kiçik sətirlər (≤ 4 KB) | yox | freshness = snapshot map lookup |

Hədəflər (yoxlanılacaq, M5/N7-də ölçülür): qraf sorğuları warm p95 < 100 ms (50k fayl); push-dan sonra ≤ 100 fayl
dəyişikliyində incremental build < 1 s; 50k faylın ilk tam build-i < 30 s fonda; push latency-yə təsir 0
(hər şey fonda); `get_context` p95 < 150 ms. Benchmark H-in metodikası ilə (disk-backed test Postgres).

Konfiqurasiya (`fullrepo.graph.*`, `fullrepo.context.*`): `enabled`, `max-stored-per-repo`, `cache.max-bytes`,
`cache.max-entries`, `max-impact-depth`, `context.max-entry-bytes`, `context.max-sources`.

## Təhlükəsizlik
- Bütün endpoint-lər oxuma icazəsi + `visible()` (H ilə eyni); qraf/entry cache-ində icazə saxlanmır.
- Context entry məzmunu audit-ə yazılmır (yalnız id, scope, path). Secret scan (E) qaydası aktivdirsə `write_context`
  məzmunu da yoxlanır.
- Task token yalnız öz scope-undakı path-lar üçün entry yaza bilər.

## Mərhələlər və sıra

**M** (N M-dən asılıdır: symbol aralıqları, impact):
- M1. Lexer + blob faktları (TS/JS, Rust, Python), `fullrepo_graph_blobs`, indeksator ikinci keçidi, `extractor_version`.
  Golden fixture testləri hər dil üçün (dinamik hallar daxil).
- M2. Resolver-lər (relative, tsconfig paths, Rust module ağacı + workspace, Python package), qraf build (tam +
  incremental), `fullrepo_graph_snapshots`, LRU, coverage.
- M3. REST: map, file, symbol, impact (`paths`/`symbol`/`base..head`), status + contract testlər.
- M4. MCP 4 tool + `docs/MCP.md`; web panellər (Dependencies, PR Impact, Map).
- M5. Dəqiqlik yoxlaması real repolarda (FullRepo özü, bir TS layihəsi): `exact`/`resolved` əlaqələrdən nümunə
  əl ilə yoxlanır, yalan dəqiq əlaqə = 0 hədəfi; performance benchmark.
- M6 (sonra). İkinci dil dalğası.

**N**:
- N1. Sxem + REST CRUD (silmə yox), dublikat/supersede/confirm.
- N2. Freshness (fayl + symbol `range_hash`), rename tolerantlığı.
- N3. `read_file knownHash`, `/context/changes`.
- N4. `/context` budget paketi, `taskRef` inteqrasiyası (F).
- N5. MCP 4 tool + təlimat; K3 `sinceCommit`.
- N6. Web.
- N7. Ölçmə: eyni task-ı "tam oxuma" və "get_context + changes" ilə edən agentin oxuduğu bayt / tool çağırışı sayı.

Migrasiyalar: M = `0015_graph`, N = `0016_ai_context`.

İmplementasiya bölgüsü (qaydaya görə): M1 lexer/faktlar + M2 resolver → Codex (təmiz Rust, golden testlər);
M3/M4 REST + MCP + web → Sonnet. N analoji: N1–N3 server Codex, N4–N6 Sonnet. Opus müqavilə yazır, review + merge edir.

## Sahibin qərarları (2026-12-03) — yuxarıdakı ilə ziddiyyət olarsa bu keçərlidir
1. Öz yüngül analizatorumuz. Dəqiqlik çatmasa tree-sitter sonra qiymətləndirilir.
2. İlk dil dalğası: **PHP, TS/JS, Rust, Python, C#** (C# ikinci dalğadan birinciyə keçdi). İkinci dalğa: Go, Java/Kotlin, C/C++.
3. `candidate` və `ambiguous` default gizlidir.
4. Default branch fonda, digər ref-lər ilk sorğuda.
5. Checkpoint-i müştəri saxlayır (stateless).
6. Entry 4 KB, yazma `write_enabled` ilə.
7. (2026-12-03, N başlayanda) **Məsuliyyət sərhədi:** FullRepo yalnız commit/hash əsaslı dəyişiklikləri və repository
   faktlarının aktuallığını idarə edir. Agent checkpoint, sessiya, kontekst keşi, oxuma tarixçəsi və Agent Memory / AI-nin
   şəxsi qeydləri AI Hub-ın (client-in) işidir, FullRepo-da olmur; iki məhsul arasında məcburi asılılıq yaradılmır.
   Nəticə: N1 (`fullrepo_context_entries`, `fullrepo_context_sources`), `write_context`, `confirm_context`, N6 web və
   `0016_ai_context` migrasiyası **ləğv edildi**; N2 freshness client-in göndərdiyi hash-lərlə stateless
   `check_freshness`-ə çevrildi; "dolayı mənbə" və "unverified AI note" tələbləri entry olmadığı üçün tətbiq olunmur.
   AI hansı aləti işlədəcəyini özü seçir (MCP təlimatında məcburi ardıcıllıq yoxdur). Müqavilə: `docs/AI-NATIVE-N-CONTRACT.md`.

Əlavə tələblər:
- Context entry yalnız öz faylı ilə yox, **asılı olduğu mənbələrin** dəyişməsi ilə də köhnəlir: entry yazılanda server
  mənbə symbol-larının M qrafındakı `exact`/`resolved` asılılıqlarını (1 addım, konfiqurasiya olunur) da `range_hash`/
  `blob_hash` ilə "dolayı mənbə" kimi saxlayır; cavabda `stale` səbəbi birbaşa və ya dolayı göstərilir.
- Təsdiqlənməmiş AI məlumatı fakt kimi təqdim olunmur: hər entry `verified: false|true` + müəllif agent ilə gəlir,
  MCP mətnində "unverified AI note" kimi etiketlənir; server hesabladığı faktlar (M qrafı, statistika) ayrıca bölmədə.
- Repository isolation testləri: cache (snapshot, qraf LRU, blob faktları) və context data başqa repo-ya sızmır —
  eyni məzmunlu iki repo, icazəsiz istifadəçi, task token scope-u, MCP yolu.
- Token qənaəti real task-larla ölçülür (N7): eyni task-lar "tam oxuma" və "M+N" rejimində; token/bayt/çağırış sayı və
  **nəticənin düzgünlüyü** (eyni yoxlama siyahısı ilə qiymətləndirmə) müqayisə edilir.
- Heç bir müştəriyə (Tabus, AI Hub) xüsusi məntiq yoxdur.

