# FullRepo — Roadmap

Planlaşdırılmış işlər, mərhələ-mərhələ. Hər tapşırıq ayrıca götürülə bilər.
Format və protokol qaydaları üçün: `cli/DESIGN.md`.

Prioritet: 🔴 vacib · 🟡 orta · 🟢 sonra

---

## AI ilə inkişaf (S mərhələləri, ətraflı: `docs/AI-CODING-PLAN.md`)

- [x] S1 — MCP authoring
- [x] S2 — Runner-lərin istehsal səviyyəsi (enrollment, açar rotasiyası, audit)
- [x] S3 — Repository workspace-ləri və nəzarətli icra (sandbox)
- [x] S3.1 — Universal Native Agent (`fr agent`: istifadəçinin öz kompüteri; deploy edilib, ChatGPT Plus ilə qəbul olunub)
- [x] S3.2 — Release, paylama və deployment metadata (`install.sh`, `fr self-update`, kanallar, Homebrew, VSIX; `docs/RELEASES.md`; deploy edilib 2026-12-13, 0.2.0 dərc olunub)
- [x] S4 — Brauzer və vizual test (deploy edilib, 0.3.0; `docs/AI-CODING-S4-REPORT.md`)
- [x] S5 — İnkişafın davamlılığı və AI handoff (deploy edilib, 0.4.0; cross-client qəbulu hazırlanıb; `docs/AI-CODING-S5-REPORT.md`)
- [x] S6 — İdarəetmə UI (Next.js web, runtime səhifələri, Browser və Terminal Studio; 0.5.0, `docs/UI-MODERNIZATION.md`; production qəbulu gözlənilir)
- [ ] S7 — İstəyə bağlı AI Hub inteqrasiyası
- [ ] S8 — Yekun qəbul

## Mərhələ 0 — Hazırkı işi tamamlamaq

- [x] Git repo: github.com/iSmileNgyv/fullrepo
- [x] Ad dəyişikliyi: ChronoVCS → FullRepo (crate-lər, binary-lər `fullrepo`/`fr`, `.fullrepo/`, `FULLREPO_*`, `fr_` PAT, `fullrepo_*` cədvəllər)
- [x] Java dövründən qalan hər şey silindi: köhnə formatlar, v1 API, Spring/Tomcat davranışları, Hibernate sxemi; tək xəta formatı, `/sync` protokolu, UTC tarixlər, düzgün blame
- [x] VS Code plugin 0.4.x (`vscode/`): yalnız CLI ilə işləyir (`status/log/branch/show --json`, `stash`); UI real pəncərədə yoxlanmalıdır

## Mərhələ 1 — Təhlükəsizlik və qaydalar

- [ ] 🔴 Protected branch: `main`-ə birbaşa push qadağası, yalnız PR ilə; tələb olunan review sayı
- [ ] 🔴 Server-side hook/qaydalar: push-u rədd etmək (məs. `.env`, 100 MB-dan böyük fayl, qadağan olunmuş yol)
- [ ] 🟡 Client hook-ları: `pre-commit`, `pre-push`
- [ ] 🟡 İmzalı commit-lər (ed25519) və server-də imza yoxlaması
- [ ] 🟢 Diskdə saxlanan data üçün şifrələmə; həssas repo-lar üçün end-to-end

## Mərhələ 2 — Böyük fayllar və böyük data

- [ ] 🔴 Chunking (FastCDC, ~1–4 MB hissələr): yalnız dəyişən hissə gedir, resume, 2 GiB limiti aradan qalxır
  - kiçik fayllar köhnə kimi tək obyekt; chunking məs. 8 MB-dan böyüklərə
  - protokola versiya; köhnə repolar işləməyə davam edir
- [ ] 🔴 Adaptiv kanal sayı (AIMD): sürət artırsa kanal əlavə et, 429 / sürət düşməsi → azalt
  - ölçmə (20k fayl, lokal): 1 kanal 15 s · 4 kanal 10 s · 8 kanal 10.2 s → optimal mühitdən asılıdır
- [ ] 🔴 Adaptiv sıxma səviyyəsi: `min(C, B × R)` ən böyük olan zstd səviyyəsi seçilir
  (C = sıxma sürəti, B = şəbəkə sürəti, R = sıxma əmsalı); sıxılmış fayllar (jpg, mp4, zip) sıxılmır
- [ ] 🟡 Lazy fetch / partial clone: böyük fayllar yalnız lazım olanda endirilir
- [ ] 🟡 Sparse checkout: yalnız seçilmiş qovluqlar
- [ ] 🟡 File lock: merge olunmayan binary fayllar üçün kilid
- [ ] 🟢 S3 / MinIO storage; böyük upload-lar presigned URL ilə birbaşa storage-a (server data yolundan çıxır)
- [ ] 🟢 Köhnə versiyaların avtomatik ucuz storage-a köçürülməsi

## Mərhələ 3 — Bir dəfəlik fayl göndərmə

- [ ] 🔴 `fullrepo send <fayl|qovluq>` → id; `fullrepo receive <id>` — VCS-də izlənmir
  - qovluq → tar axını → adaptiv zstd → 64 MB hissələr (SHA-256) → paralel kanallar → resume
  - client-də şifrələmə (end-to-end); açar yalnız qəbul edənə
  - server faylı N gündən sonra və ya qəbul ediləndən sonra silir
- Sıxma ölçmələri (200 MB sintetik SQL dump; real data fərqli olacaq):

  | Üsul | Nəticə | Sıxma |
  |---|---|---|
  | zip -6 | 43.5 MB | 10.3 s (tək nüvə) |
  | zstd -3 | 48.3 MB | 1.5 s |
  | zstd -9 | 40.2 MB | 2.8 s |
  | xz -9 | 32.9 MB | 256.7 s |
  | **sütun-sütun + zstd -9** | **31.2 MB** | **1.6 s** |

## Mərhələ 4 — SQL transfer (MySQL/MariaDB, PostgreSQL)

- [ ] 🔴 `fullrepo db send` / `db receive` — eyni növ bazalar arasında
  - **oxu:** paralel, eyni snapshot (PG: `pg_export_snapshot` + `COPY ... BINARY`; MySQL: `CONSISTENT SNAPSHOT`, böyük cədvəllər PK aralıqlarına bölünür)
  - **kodla:** sütun formatı, sütuna görə codec (delta, dictionary) + adaptiv zstd
  - **yaz:** paralel `COPY FROM` / `LOAD DATA LOCAL INFILE`; index və FK-lar sonradan, paralel
  - **pipeline:** bütün mərhələlər eyni anda; böyük cədvəllər əvvəl (LPT); mənbə bazaya yük limiti
  - **dəqiqlik:** hər cədvəl üçün sətir sayı + checksum; müvəqqəti cədvələ yaz, sonra dəyiş
  - **təhlükəsizlik:** end-to-end şifrələmə; baza parolu server-ə getmir
- [ ] 🔴 PII maskalama: ad, email, telefon, kart — dev/test mühitinə göndərəndə avtomatik saxtalaşdırma
- [ ] 🟡 Növlər arası (MySQL → PostgreSQL), tip çevirmələri ilə
- [ ] 🟡 İnkremental: yalnız dəyişikliklər (PG WAL, MySQL binlog)
- [ ] 🟢 ClickHouse

## Mərhələ 5 — Release və mühitlər

- [ ] 🟡 Release = kod + DB sxemi + seed data; «release 1.2-yə qayıt» hamısını birlikdə qaytarır
- [ ] 🟡 Migration-ların commit-lərə bağlanması
- [ ] 🟡 `fullrepo env sync staging`: kod + (maskalanmış) baza + storage bir əmrlə
- [ ] 🟡 Webhook-lar və CI: push/release → build/deploy

## Mərhələ 6 — Gündəlik rahatlıq

- [x] `stash` (push/pop/list)
- [ ] 🟡 Tag-lar, `cherry-pick`
- [ ] 🟢 `watch` / sync rejimi (Dropbox kimi, tarixçə ilə) — kod yazmayanlar üçün
- [ ] 🟢 Web-dən fayl yükləmə və köhnə versiyanı bərpa
- [ ] 🟢 Server backup və replika (mirror)

## Mərhələ 7 — Interfeys (sonra)

- [ ] 🟢 Web UI
- [ ] 🟢 VS Code plugin: Marketplace-ə çıxarmaq
