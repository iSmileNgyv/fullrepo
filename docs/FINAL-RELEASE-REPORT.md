# FullRepo yekun buraxılış hesabatı

**4 dekabr 2026 · main.** Sınağın başlanğıc commit-i `31a9128`, buraxılış namizədi `ed24115`. Namizəd commit CLI sınaq quruluşundakı düzəlişi və onun regresiya yoxlamasını ehtiva edir. Xam ölçmələr [benchmarks/final/2026-12-04](../benchmarks/final/2026-12-04/) qovluğundadır.

## Funksional və regresiya sınaqları

| Sınaq | Nəticə |
| --- | --- |
| Rust workspace | 542 keçdi, 0 uğursuz, 5 standart olaraq buraxıldı. Dörd benchmark ayrıca keçdi, qalanı `PackReader` doc nümunəsidir. |
| REST contract | 234/234, release server və ayrı PostgreSQL bazası |
| CLI E2E | Düzəlişdən sonra 11/11. Device login, clone, fetch, push/pull, konflikt və merge, release, 60 MB fayl üçün SHA-256 |
| MCP | İzolyasiya edilmiş serverdə protokol açılışı və reyestrdəki 39/39 alətin uğurlu çağırışı. Yazma alətləri yalnız test repozitoriyasında işlədildi. |
| Web UI | Build və lint keçdi. Headless Chromium-da 14 funksional yoxlama və runtime exception nəzarəti keçdi. Login görünüşü, repository, branch, kod, axtarış nəticəsi, protected paths, PR, release, task, finding, docs, automation və map render edildi. Autentifikasiyalı sorğular real lokal API-yə test tokeni ilə getdi. Canlı Keycloak OTP/SSO axını bu brauzer sınağında yoxlanmadı. |
| VS Code | TypeScript compile və 12/12 unit testi keçdi. Real VS Code 1.90.2 Extension Host-da 4/4 smoke keçdi. Extension aktivləşdi, repozitoriya yaradıldı, Stage All və Unstage All real CLI indeksində təsdiqləndi. |
| Statik yoxlama | `cargo fmt --all -- --check` və `cargo clippy --workspace --all-targets -- -D warnings` keçdi. |

Workspace və contract repozitoriya, branch/merge, PR, release, task token, rules, findings, docs və automation axınlarını əhatə etdi. Smart Search, Dependency Graph, Incremental Context və Batch Reads ayrıca yoxlandı. Analizator testləri PHP, TypeScript/JavaScript, Rust, Python, C# və Java-nı əhatə etdi. Java üçün Gson real repozitoriyası da indeksləndi.

İlk iki CLI E2E startında migration 12 `gin_trgm_ops` tapa bilmədi. Test DB-də `pg_trgm` `public` sxemində idi, runner-in `search_path`-ında isə yalnız yeni test sxemi var idi. `ed24115` ortaq extension-ı hazırlayır, test sxemini axtarış yolunda birinci saxlayır və axtarış cədvəlinin məhz həmin sxemdə yarandığını yoxlayır. Eyni quruluşdan istifadə edən remote benchmark runner-i də düzəldildi.

## Performans və sabitlik

| Public repozitoriya | Import edilən / qraf faylı | Mənbə MB | Push ms | İndeks / qraf hazır, s | Server pik RSS MB | DB artımı MB | Map / code search p95, ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Flask `49943b5` | 231 / 83 | 1,45 | 758 | 3,79 / 4,28 | 45,7 | 5,55 | 6,59 / 52,78 |
| ripgrep `3e85c6c` | 223 / 105 | 3,36 | 222 | 1,81 / 3,66 | 40,6 | 3,06 | 6,65 / 119,78 |
| CPython v3.13.0 `60403a5` | 4 701 / 1 976 | 85,14 | 3 372 | 73,31 / 76,82 | 223,9 | 87,79 | 231,91 / 656,01 |

- Lokal release server, PostgreSQL 17 və loopback. Latency hər sorğu növü üçün 200 ardıcıl, əvvəlcədən isidilmiş sorğudan hesablandı. CPython xəritəsi default 64 MiB qraf keşinin tavanını keçdi və keşə qəbul edilmədi. Cədvəldə import zamanı RSS ölçülüb.
- 20 000 fayllıq sintetik CLI benchmark da keçdi. İlk push 5,18 s, clone 7,21 s, 100 dəyişən fayl üçün push 0,54 s, pull 0,49 s. Serverin push zamanı pik RSS-i 50,31 MiB, diskdə blob qovluğu 236 MiB.
- Paralel sınaqda dörd müstəqil hesab 24 push, 24 pull, 48 MCP çağırışı etdi. Uğursuzluq 0. P50/p95 müvafiq olaraq 118,93/191,19 ms, 86,41/142,36 ms, 8,96/38,93 ms. Server pik RSS 37,3 MiB, OS CPU nümunələrində pik 115,1%, bir nüvə 100% qəbul edilir.
- 3 000 fayllıq əlavə search sınağında dörd istifadəçi və 20 push ilə 320 qarışıq search sorğusu səhvsiz keçdi. Code search p95 108,74 ms, `all` p95 124,23 ms. Server pik RSS 76,63 MiB, pik CPU 227%, yeni indeks işinin bitməsi 2,21 s. Search indeksləri və əlaqəli cədvəllər 15,05 MiB.
- Slim tarixçəsində 20 ardıcıl commit üçün incremental və full qraf eyni oldu. Incremental 66, full 2 500 faylı relink etdi. Ayrı release-server replay-də eyni Slim tarixçəsinin son üç commiti hər iki intervalda bayt-bayt eyni snapshot verdi. Mövcud benchmark skriptində bu iki run `ripgrep-hist` adı ilə görünür, mənbə Slim-dir. Default intervalda üç addımdan biri partial-build ardıcıllığı səbəbilə full relink etdi.
- FullRepo tarixçəsində incremental kontekst 6/6 və 16/16 dəyişən faylı tapdı. Tam oxuma 1 044 082 bayt idi, delta oxuma 46 459 və 131 738 bayt. Delta oxuma dəyişən sətirlərin 100% və 92%-ni əhatə etdi. Batch Reads ölçmə testi ayrıca keçdi.
- Lokal qəfil `SIGKILL`-dən sonra server 0,302 saniyədə `/healthz` qaytardı. Commit ID, blob hash-i və MCP sətir aralığı bərpadan əvvəlki cavabla eyni idi. Workspace graceful shutdown, deadline, DB backoff, indeksator restart və real DB+blob backup/restore sınaqlarını keçdi. Bərpa olunmuş test repozitoriyasında commits, tree, search, graph, blob və yeni push yoxlandı.

## Təhlükəsizlik

Təhlükəsizlik və sabitlik üzrə seçilmiş 128 workspace və 59 contract sınağı keçdi. Bu qruplar yuxarıdakı ümumi saylara daxildir. Yoxlamalar repozitoriyalararası izolasiya, branch/merge və protected paths üzrə icazələr, token vaxtının bitməsi, ləğvi və zəncir üzrə invalidasiya, REST/MCP audience və scope ayrılığı, anonim girişin rəddi, başqa repozitoriyanın path və qraf məlumatının gizliliyi, webhook idarəetmə icazəsi, HMAC, retry və private target siyasətini yoxladı. Rate limit, MCP request/response və tree limitləri, search timeout, graph build deadline və paralel pack yoxlamaları keçdi. Bu əhatədə açıq critical/high problem aşkar edilmədi.

Əvvəldən sənədləşdirilən risk qalır. PR və push automation trigger-i commit-dən sonra yazıldığı üçün proses həmin aralıqda çökərsə trigger itə bilər. Daha böyük paralel istifadəçi sayı və uzunmüddətli yük ölçülmədi.

## AI effektivliyi

Bütün rejimlərdə eyni 6 tapşırıq, `claude-sonnet-5-5`, effort `low`, eyni tapşırıq mətni və cavab formatı. **Limitlər hər tapşırıq üçün 20 dəqiqə və 2 USD, bütün benchmark üçün 3 saat və 40 USD.** Limitə çatan run uğursuz sayılır. Lokal və MCP snapshot-ları eyni Git versiyalarından götürüldü, test credential-ları və lokal konfiqurasiya xaric edildi. Agent əlçatan aləti özü seçdi.

Tapşırıqlar ripgrep-də real rəng regresiyasının araşdırılması və signature təsir analizi, Flask request lifecycle, Gson recursive adapter mexanizmi, Slim marşrut qərarları və FullRepo-da incremental oxumanın ardıcıl REST/MCP izlənməsi idi. Hər tapşırıq ayrıca sessiyadır, T5 və T6 daxilində mərhələlər ardıcıl verildi. Ayrı sessiyalar arasında agent yaddaşı ölçülmədi.

| Rejim | Uğur | Precision / recall | Input / cache yaradılan / cache oxunan / output token | Vaxt cəmi / median, s | Çağırış | Tool nəticəsi, bayt | Xərc, USD | Uğurlu tapşırıq başına USD |
| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| A — lokal + standart alətlər | 6/6 | 100% / 100% | 40 / 33 968 / 144 020 / 8 258 | 83,90 / 13,43 | 20 | 37 768 | 0,2473 | 0,0412 |
| B — yalnız FullRepo MCP | 4/6 | 95,37% / 95,83% | 48 / 51 595 / 370 517 / 8 849 | 92,66 / 15,25 | 26 | 60 383 | 0,3691 | 0,0923 |
| C — lokal + FullRepo MCP | 5/6 | 95,24% / 100% | 44 / 45 023 / 363 380 / 7 682 | 89,22 / 14,15 | 18 | 31 389 | 0,3297 | 0,0659 |

18 nəticənin Claude Code tərəfindən göstərilən cəmi 0,9461 USD-dir. Xərc provayderin hesablama göstəricisidir. Tool nəticələrinin UTF-8 ölçüsü istifadə edilib. İlkin scorer eyni düzgün intervaldan ikinci istinadı da səhv sayırdı və hər rejimə 2/6 verdi. Cədvəldə əlavə düzgün istinadlar qəbul edilib, gözlənilən interval çatışmayanda və ya yanlış istinad qalanda tapşırıq uğursuz sayılıb. Hər iki score xam fayllarda saxlanıb. T5-də stream parser-in tip xətasından sonra yalnız saxlanmayan run təkrar edildi. Onun ilkin xərci ölçülməyib, ən çox 2 USD əlavə büdcə rezervi ilə ümumi limitin daxilində qaldı. Kiçik nümunə və provider cache fərqləri rejimlərin ümumi üstünlüyünü sübut etmir.

## Production qərarı

**Deploy olundu.** Məcburi workspace, contract və təhlükəsizlik sınaqları keçdi. Açıq critical/high problem aşkar edilmədi. `ed24115` istehsalat image-i `3b7838fa1608`, rollback image-i `fullrepo:prev` = `d61943a6c520`. Migrasiya 15 uğurla tətbiq olundu və rollback tələb olunmadı.

- Backup dəsti `/srv/fullrepo/backups/fullrepo-20261204T002812Z-pre-ed24115/` qovluğundadır. `database.dump` 27 321 736 bayt, `blobs.tar.gz` 67 210 678 bayt. Yazmalar server dayandırılaraq kəsildi, əvvəl DB, sonra blob volume götürüldü. `pg_restore --list` 43 cədvəlin data bölməsini göstərdi, tar siyahısında 10 043 element var. `SHA256SUMS` hər iki fayl üçün keçdi. Bir backup dəsti və bir `prev` image saxlanıldı, əvvəlki SQL backup və köhnə `prev` silindi.
- Production qrafı 00:30:02 UTC-də hazır idi. 5 399 graph fact, 1 hazır default-branch snapshot və 9 784 indekslənmiş blob müşahidə edildi. Qraf 7 263 fayl və 20 388 əlaqə göstərdi, gözləyən fayl 0, qeydə alınan build vaxtı 47,63 saniyə idi. Deployment nümunələrində serverin pik CPU-su 108,67%, pik yaddaşı 210,1 MiB idi. PostgreSQL-in pik CPU-su 42,03%, pik yaddaşı 144 MiB, DB ölçüsü 95 → 98 MB. İndeksləmə zamanı public health yoxlamaları keçdi.
- Public `/healthz`, `/login` və MCP OAuth metadata HTTP 200 qaytardı. Anonim `/api/auth/self` və MCP POST HTTP 401 qaytardı. Docker server health-i `healthy` oldu, son yoxlamada restart sayı 0 idi.
- **Codex** — cari sessiyanın FullRepo connector-u production-da autentifikasiyalı `list_repositories` çağırışını keçdi. Production audit jurnalında uğurlu çağırış təsdiqləndi. Connector scope-unda FullRepo mənbə repozitoriyası olmadığı üçün həmin repoya code-read aparılmadı. Ayrı Codex CLI sessiyasında production credential ilə smoke edilmədi.
- **Claude** — real Claude Code lokal MCP ilə B və C rejimlərində işləyib. Production smoke edilmədi, lokal production PAT üçün Keychain girişi interaktiv təsdiq olmadan tamamlanmadı.
- **ChatGPT** — ayrıca production smoke edilmədi. Computer Use ChatGPT tətbiqinə girişi blokladı və bu sınaq üçün ayrıca autentifikasiyalı ChatGPT connector sessiyası yoxlanmadı.

### Rollback

1. `/srv/fullrepo` altında yalnız `server` xidməti dayandırılır. `fullrepo:prev` digest-i `d61943a6c520` ilə tutuşdurulur. Backup faylları `SHA256SUMS` ilə yoxlanır.
2. Migrasiya 15 yazılıbsa, `database.dump` boş PostgreSQL bazasına `pg_restore --exit-on-error` ilə bərpa edilir. Dayanmış servisin DB adı bərpa olunmuş bazaya keçirilir. Çıxarılan baza məlumatların sonradan yoxlanması üçün saxlanır.
3. Blob volume zədələnibsə, `blobs.tar.gz` boş volume-a açılır, sahiblik `10001:10001` edilir və Compose həmin volume-a yönləndirilir. Yalnız image/migrasiya rollback-i üçün mövcud content-addressed volume saxlanılır. Tam bərpa qaydası [deploy/README.md](../deploy/README.md#backup-and-restore) sənədindədir.
4. `docker tag fullrepo:prev fullrepo:latest`, sonra `docker compose up -d --no-deps --no-build --force-recreate server` icra edilir. Docker health, public `/healthz`, login, anonim girişin rəddi və əvvəlki migrasiya səviyyəsi yoxlanır.
