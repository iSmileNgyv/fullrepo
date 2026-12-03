# N — Incremental AI Context: müqavilə

Plan: `docs/AI-NATIVE-MN-PLAN.md` (N bölməsi + "Sahibin qərarları", 7-ci qərar burada əsasdır). Kod: `cli/crates/fullrepo-server/src/context.rs`.

## Məsuliyyət sərhədi (məcburi)

FullRepo **repository faktlarını və onların aktuallığını** idarə edir: commit-lər, blob hash-ləri, symbol hash-ləri,
"X commit-dən bəri nə dəyişib", qraf əlaqələri, findings/docs/rules. Bunların hamısı sorğu anında mövcud cədvəllərdən
hesablanır.

FullRepo-da **yoxdur və olmayacaq**: agent checkpoint-i, sessiya, kontekst keşi, "AI nəyi oxuyub" tarixçəsi, agent
yaddaşı / AI-nin yazdığı qeydlər (plandakı `fullrepo_context_entries`, `write_context`, `confirm_context`, N6 web).
Bunlar AI Hub-ın və ya digər client-in işidir. Client hash-ləri və `asOf` commit-ini özü saxlayır və geri göndərir.
FullRepo AI Hub-dan, AI Hub FullRepo-nun daxili vəziyyətindən asılı deyil: əlaqə yalnız açıq REST/MCP müqaviləsidir.
Yeni migrasiya, yeni cədvəl, yeni konfiqurasiya, yeni asılılıq yoxdur. Audit-ə mövcud qayda ilə yalnız route yazılır
(`context.files`, `context.changes`, `context.freshness`), hash siyahısı və məzmun yazılmır.

## API

Tam forma: `contract-tests/API.md` → 4.3 (REST) və 4.10 (MCP). Qısa:

| | Nə edir |
|---|---|
| `GET /content/{path}?knownHash=` / `If-None-Match` | Hash eynidirsə 304, məzmun yox. Hər cavabda `ETag` = blob hash. MCP `read_file`: `hash` sahəsi, `knownHash` → `unchanged: true`. |
| `GET /context/files?paths\|taskRef&ref&budget` | Fayllar üçün server faktları: hash, sətir sayı, symbol-lar (aralıq + hash), exact/resolved `imports`/`usedBy`, aktiv findings, bağlı docs, aktiv qayda növləri, project context başlıqları, 1 addım qonşuların hash-ləri; `budget` simvol limiti, `omitted`. MCP `get_code_context`. |
| `GET /context/changes?since&ref&paths&limit` | Delta: fayl statusu (rename daxil), hash-lər, sətir sayları, symbol delta (changed/added/removed), `outsideSymbols`, qraf impact-i (depth 1), findings, docs, dəyişən qaydalar; `asOf`. MCP `get_changes_since`. |
| `POST /context/freshness` | Client-in bildiyi fayl/symbol hash-lərinin statusu: fresh / changed / deleted / moved / missing / not_analyzed. MCP `check_freshness` (read-only). |

Symbol hash: SHA-256-nın ilk 16 hex-i; symbol-un `line..endLine` sətirləri, sətir sonu boşluqları və boş sətirlər atılır,
ortaq girinti çıxılır (daxili girinti saxlanılır: Python-da blokdan çıxan sətir hash-i dəyişir; test edilib). Symbol-a
düşməyən dəyişikliklər `/context/changes`-də `outsideSymbols` aralıqları kimi qaytarılır.
Symbol-lar M analizatorunun `extract`-ı ilə blob-un özündən çıxarılır (qrafın hazır olmasını gözləmir). Fayl hash-i =
blob hash (məzmun ünvanlı). Limitlər: 50 path, 500 freshness elementi, sorğu başına 100 analiz olunan blob, blob ≤
`fullrepo.search.max-file-bytes`.

## Təhlükəsizlik və izolyasiya
- Hər endpoint `authorized(.., Read)` + `visible()`; commit, ref və blob yalnız həmin repository-də axtarılır
  (`repository_id`), başqa repo-nun commit-i `since`/`ref` kimi 404 verir. Cache yoxdur.
- Task token yalnız öz repository-sini oxuyur (mövcud `task_scope` + icazə yoxlaması).
- Testlər: `tests/context.rs` (eyni məzmunlu iki repo, icazəsiz istifadəçi REST + MCP, başqa repo-nun task token-i).

## MCP təlimatı
Alətlər seçim kimi təsvir olunur, məcburi ardıcıllıq yoxdur ("use the tools that fit the task"). Automation şablonları
(K3) kontekstdə `since` varsa `get_changes_since`-i seçim kimi qeyd edir; `since` K3-də artıq var idi (son uğurlu run-un head-i).

## Geriyə uyğunluq
Mövcud cavablara yalnız sahə əlavə olunub (`ETag`, MCP `read_file.hash`); `knownHash` verilməyəndə davranış dəyişməyib.
`tasks.rs`-dən branch dəyişiklikləri funksiyası ayrıldı, `docs.rs`-ə bağlı docs sorğusu köçürüldü (davranış eyni).
