# AI-native FullRepo — plan və kontekst

> **Bu sənəd nə üçündür:** yeni söhbətdə (və ya `/clear`-dən sonra) heç nəyi yenidən
> izah etmədən işə davam etmək üçün. Məhsul ideyası, qəbul olunmuş qərarlar, nəyin nə
> üçün olduğu və iş planı (development to-do) buradadır. İş irəlilədikcə checkbox-ları və
> "Cari vəziyyət" bölməsini yenilə.
>
> Mənbə: Notion "Product Ideas — AI-native FullRepo" (8 konsept mockup) + müzakirə,
> həmçinin docs müəllifinin tənqidi (2026-12-02). Status: **A–H tamamlandı (2026-12-03); növbəti I.**

---

## 1. Məhsul nədir

FullRepo — öz VCS-imiz (Rust CLI `fullrepo`/`fr` + server + web UI + VS Code plugin).
Git-in hər funksiyasını təkrarlamaq məqsəd deyil. Məqsəd: **AI-ın təbii istifadəçisi
olduğu repository**. AI sonradan əlavə olunmuş chatbot deyil.

Məhsul prinsipi: backend mürəkkəb ola bilər, amma istifadəçinin gördüyü UI və əmrlər
sadə qalır. Təhlükəsizlik server səviyyəsindədir, **AI və insan eyni qaydalara tabedir**.

## 2. Əsas model — beyin AI-dır, FullRepo onun yaddaşı və qaydalarıdır

FullRepo özü analiz etməyə çalışmır (security scanner, "docs köhnəlib" detektoru və s.
yazmırıq). Xarici AI (ChatGPT, Claude, Copilot, …) FullRepo-ya **MCP plugin** kimi
qoşulur və analizi o edir. FullRepo ona bunları verir:

| | Nə edir | Nümunə |
|---|---|---|
| **Gözlər** (read tool-lar) | AI repo-nu oxuyur | kod, diff, commit, PR, docs, task, qaydalar |
| **Əllər** (write tool-lar) | AI nəticəni FullRepo-ya yazır | "merge-də security bug", "bu docs köhnəlib", docs yeniləmə, hesabat şərhi |
| **Qaydalar** | Server AI-nin yazdığına reaksiya verir | açıq critical finding → merge bloklanır |
| **Yaddaş** | Hər şey saxlanır | sabah başqa AI qoşulsa, əvvəlki tapıntıları və hesabatları oxuyur |

Ssenari: "ChatGPT, payment PR-ına bax" → AI MCP ilə diff-i oxuyur → SQL injection tapır →
`report_finding(...)` çağırır → finding web UI-da PR səhifəsində görünür → qayda merge-i
bloklayır → insan baxıb təsdiqləyir və ya "false positive" deyir.

**Web UI insan üçün, MCP AI üçün interfeysdir.** İkisi də eyni server API-si və eyni
qaydalar üzərindədir. MCP ayrıca məntiq deyil, server API-sinin nazik adapteridir.

## 3. Qəbul olunmuş qərarlar (yenidən müzakirə etmə)

1. **Saxlama sadədir, etibar çətindir.** Docs müəllifi düzgün qeyd etdi: "sadə CRUD"
   production üçün yetərli deyil. Aşağıdakı qaydalar məcburidir:
   - Kim, hansı token-lə, nə vaxt yaratdı — **server özü doldurur**, AI-nin dediyinə güvənmir.
   - Finding **commit ID + fayl + sətir aralığına** bağlıdır.
   - **Dublikat yoxdur:** fingerprint (fayl + kateqoriya/qayda + kod fraqmentinin hash-i).
     Eyni şeyi ikinci AI tapanda yeni finding yox, mövcuda "təsdiqləyən" əlavə olunur
     (iki AI-nin tapması etibarı artırır).
   - Kod dəyişəndə əlaqəli finding/docs avtomatik **"yenidən yoxlanmalı"** olur.
     FullRepo yalnız işarələyir, yenidən analizi AI və ya insan edir.
   - **Silmə yoxdur**, yalnız status + məcburi səbəb:
     `open → confirmed | dismissed | false_positive | fixed | needs_recheck`.
     Merge-i bloklayan finding-i bağlamaq **insan təsdiqi** tələb edir. Əks halda AI öz
     tapıntısını bağlayıb qaydadan yayına bilər.
   - Audit mənbəyi göstərir, doğruluğu sübut etmir. Ona görə finding təsdiq statusu və
     **agent dəqiqliyi** (təsdiqlənən / ümumi, false positive nisbəti) saxlanılır.
2. **Rəqəmləri FullRepo hesablayır, AI yalnız şərh yazır.** Hesabatlarda commit, PR,
   finding sayı serverdən gəlir. AI saymır, çünki səhv sayar və ya uydurar.
3. **Project Context ayrıca sistem deyil.** Native Docs-un içində xüsusi bölmədir.
   `get_project_context` həmin səhifələri qaytarır.
4. **Reports ayrıca modul deyil.** Docs-da "Reports" bölməsidir (versiya tarixçəsi,
   axtarış və MCP oxuması hazır gəlir).
5. **Məxfilik:** token və məxfi məzmun loglara yazılmır. Axtarış və MCP cavabları oxuma
   icazəsinə və Protected Paths-ə tabedir. Qorunan fayl heç bir yolla sızmamalıdır.
6. **Snapshots (DB, storage, env) hələlik yoxdur.** Deploy alətinin işinə yaxındır.
7. **FullRepo-da task olmur.** Task meneceri deyil, məqsədi bu deyil. Task-lar **xarici
   sistemdə** (müştəridə) yaranır və idarə olunur. FullRepo yalnız task-ın repo tərəfini
   verir: Task Token (məhdud path-lar, müddət, merge icazəsi), branch, audit, findings.
   Bunlar xarici task ID-sinə (`taskRef`, məs. `MT-227`) **sadə mətn istinadı** kimi bağlanır.
   FullRepo task obyekti saxlamır.
8. **Heç bir müştəri hardcode olunmur.** FullRepo müstəqil məhsuldur, onu başqa sistemlər
   istifadə edir. AI Hub sadəcə müştərilərdən biridir. Kodda, API-də, sxemdə və UI-da
   "AI Hub" adı keçmir. İnteqrasiya ümumi mexanizmlərlə gedir: Task Token API, webhooks,
   MCP. İstənilən sistem (AI Hub, Jira-bot, CI, öz skriptin) eyni yolla qoşulur.

## 4. MCP nə vaxt yazılır? — nə birinci, nə sonuncu

1. **Əvvəl bünövrə:** agent kimliyi + audit. Hər AI əməliyyatı kimə məxsus olduğunu bilməlidir.
2. **Sonra nazik MCP skeleti:** yalnız artıq olan funksiyalar üzərində, read-only. Erkən
   lazımdır ki, real ChatGPT/Claude ilə sınayaq və tool dizaynını vaxtında düzəldək.
3. **Sonra hər yeni modul bütöv gəlir:** DB sxemi → server API → web UI → MCP tool-lar.
   "MCP-ni sona saxlamaq" qadağandır, çünki məhsulun əsas istifadəçisi AI-dır.

## 5. Artıq nə var (üstündə qururuq)

Server: `cli/crates/fullrepo-server/src/`. Mövcud modullar: repositories, branches, commits,
diff/compare, blame/history, browse/tree, **pulls**, merge, releases, tags, **path_rules**
(Protected Paths), **task_tokens**, **webhooks**, integrations, oidc/web_auth (SSO:
auth.iso.com.az), security. Migrasiyalar: `0001_init` … `0004_task_tokens`.

- Task Tokens → AI Task Workspace (F) və agent kimliyi (A) bunun üstündədir.
- Path Rules → Repository Rules (E) bunun genişlənməsidir.
- Webhooks → xarici sistemlərə hadisə göndərmək (nümunə müştəri: AI Hub, bax `docs/AI-HUB-INTEGRATION.md`).
- Ümumi roadmap (VCS hissəsi: chunking, protected branch, …): `ROADMAP.md`.

## 6. Modullar — nə üçündür

| Modul | Nə üçündür | Concept |
|---|---|---|
| A. Agent kimliyi + Audit | AI-yə repo verməyin etibarlı olması: kim nə oxudu, nə yazdı, nə bloklandı. Şirkətlərə satış arqumenti. | 7 |
| B. MCP skeleti | AI-nin FullRepo-ya qoşulma nöqtəsi; bütün sonrakı modulların AI tərəfi. | — |
| C. Findings | AI tapıntılarının (security, performance, quality, docs) etibarlı saxlanması və merge qaydalarına bağlanması. | — |
| D. Native Docs + Context | Notion-a ehtiyac qalmasın; AI hər dəfə layihəni yenidən öyrənməsin. | 1, 2 |
| E. Repository Rules | İnsan və AI üçün eyni server qaydaları. UI-dan idarə olunur. | 6 |
| F. AI Task Workspace | Xarici task-ın repo tərəfi: məhdud branch + token, nə dəyişdi, nə bloklandı, findings — task ID-yə görə bir səhifədə. FullRepo-da task obyekti yoxdur. | 3 |
| G. Reports | Həftəlik hesabat: rəqəmlər serverdən, şərh AI-dan. | — |
| H. Smart Search | Kod, docs, commit, finding üzrə axtarış. AI bütün repo-nu oxumasın. | 5 |
| I. Smart Commands | Gündəlik CLI işlərini sadələşdirmək. | 4 |

## 7. İş planı (development to-do — FullRepo funksiyası deyil)

### A — Bünövrə: agent kimliyi + audit
- [x] A1. Token-ə `kind` (human / ai) və `agent` (ad/model) sahəsi; Task Token-lərlə uyğunlaşdırma
- [x] A2. Audit Log cədvəli + yazıcı: token, agent, əməliyyat, obyekt, nəticə (icazə / blok); məzmun yazılmır
- [x] A3. Mövcud əməliyyatları audit-ə qoşmaq: push, read, path-rule bloku, merge, token yaratma/ləğvi
- [x] A4. Web UI: repo üzrə "AI activity" səhifəsi

### B — MCP skeleti (read-only)
- [x] B1. MCP server: server daxilində `/mcp` endpoint (qərar 2026-12-02: endpoint, ayrıca binary yox); PAT/Task Token ilə auth. Müqavilə: `docs/AI-NATIVE-B-CONTRACT.md`
- [x] B2. Tool-lar: `list_repositories`, `get_tree`, `read_file`, `list_commits`, `get_commit`, `compare`, `list_branches`, `list_pulls`, `get_pull`
- [x] B3. Bütün tool-larda icazə və Protected Paths filtri; hər çağırış audit-ə yazılır
- [x] B4. Real qoşulma testi + quraşdırma sənədi (`docs/MCP.md`, web "Connect AI"). ChatGPT OAuth ilə prod-da test olundu (2026-12-02); claude.ai test olunmayıb (client `fullrepo-mcp-claude` hazırdır)

### C — Findings
- [x] C1. Sxem: repo, commit, fayl, sətirlər, kateqoriya, severity, fingerprint, status, səbəb, yaradan agent/token, təsdiqləyənlər
- [x] C2. API: yaratma (fingerprint dedup), status dəyişmə (səbəb məcburi, bloklayan üçün insan), siyahı/filtr; silmə yoxdur
- [x] C3. Push-da əlaqəli sətirlər dəyişibsə → `needs_recheck`
- [x] C4. Web UI: repo üzrə Findings siyahısı + detal + fayl görünüşündə banner. PR paneli PR UI yazılanda (PR səhifəsi hələ placeholder-dir)
- [x] C5. MCP: `report_finding`, `list_findings`, `confirm_finding`, `update_finding_status`
- [x] C6. Agent dəqiqliyi statistikası

### D — Native Documentation + Project Context
- [x] D1. Sxem: səhifə iyerarxiyası, Markdown, versiya tarixçəsi
- [x] D2. Səhifəyə path bağlamaq (`src/payments/**`); path dəyişəndə səhifə "köhnə ola bilər" olur
- [x] D3. AI-nin "docs köhnəlib" işarəsi — finding yox, docs-un öz hadisə cədvəlində (`fullrepo_doc_events`), çünki docs repo faylı deyil
- [x] D4. Context bölməsi: Overview, Architecture, Business rules, Coding standards, Access rules, Known issues
- [x] D5. Web UI: Docs tab + Context səhifəsi
- [x] D6. MCP: `get_project_context`, `list_docs`, `read_doc`, `write_doc`, `mark_doc_outdated`

### E — Repository Rules
- [x] E1. Path Rules-u ümumi qaydalar sisteminə genişləndirmək (UI-dan idarə)
- [x] E2. Qaydalar: `.env` bloku, migration qorunması, `main` üçün review, secret aşkarlama, commit-də task reference, AI dəyişikliyinə insan təsdiqi
- [x] E3. Qayda: açıq high/critical finding varsa merge olmaz
- [x] E4. MCP: `get_rules` (AI qaydaları əvvəlcədən bilsin)

### F — AI Task Workspace (task-lar xarici sistemdədir, burada yalnız repo tərəfi)
- [x] F1. Task Token-ə xarici task istinadı (`taskRef`, məs. `MT-227`) + token yaradılanda avtomatik branch (`ai/<taskRef>`)
- [x] F2. Task token yalnız öz branch-ına push edə bilər (serverdə)
- [x] F3. Bitmə: AI hesabatı yazır (docs/report), token ləğv olunur; ümumi webhook hadisəsi (`task.finished`) — kim abunədirsə alır
- [x] F4. Web UI: `taskRef` üzrə səhifə — token, branch, dəyişən fayllar, bloklananlar (audit), findings
- [x] F5. MCP: `get_task_scope` (öz token-inin path/branch/müddətini görsün), `finish_task`

### G — Reports
- [x] G1. Server statistikası: commit, PR, yeni findings, köhnə docs (dövr üzrə, kateqoriyaya görə)
- [x] G2. Docs-da "Reports" bölməsi: rəqəmlər serverdən, şərh AI-dan
- [x] G3. MCP: `get_repo_stats`, `write_report`

### H — Smart Search
- [x] H1. Full-text: kod, path, docs (context/reports daxil), commit, findings, PR, task, release
- [x] H2. Symbol search (regex ilə çıxarılır, tree-sitter yox) + faylın outline-ı
- [x] H3. Semantic search serverdə yoxdur (sahibin qərarı): semantikanı MCP ilə qoşulan AI edir; server
  axtarış strategiyası təlimatı + `read_file` sətir aralığı verir. Embedding/pgvector/xarici servis yoxdur
- [x] H4. MCP: `search`, `get_file_outline` (icazə filtri məcburi)

### I — Smart Commands (CLI)
- [x] I1. `fr save "msg"` (add + commit), `fr sync` (pull + push)
- [x] I2. `fr changes`, `fr whoami`, `fr doctor`
- [x] I3. `fr task start <taskRef>` / `status` / `finish` (xarici task üçün branch/token; FullRepo-da task yaratmır)
- [x] I4. `fr undo`: əməliyyat jurnalı `.fullrepo/oplog` (son 50), push olunmuş commit-i geri almır

### K — Automation & Scheduled Workflows (müqavilə: `docs/AI-NATIVE-K-CONTRACT.md`)
FullRepo AI işlətmir: automation təyini, cədvəl/hadisə trigger-i, run növbəsi, status, retry, audit FullRepo-dadır;
işi xarici agent MCP (pull) və ya webhook (push) ilə görür. Lifecycle: `pending → running → completed | failed | cancelled`.
- [x] K1. Sxem: automations + runs
- [x] K2. Scheduler (cron + timezone), event trigger-ləri (PR açıldı/yeniləndi, push), lease/timeout/retry
- [x] K3. Növ üzrə server konteksti + default təlimat şablonları
- [x] K4. REST API (admin idarə edir, AI token automation yarada bilməz), claim/heartbeat/complete, nəticələrin Findings/Reports/Docs-a bağlanması
- [x] K5. MCP: `list_automation_runs`, `claim_automation_run`, `complete_automation_run`
- [x] K6. Web UI: Automations (yarat, redaktə, aktiv/deaktiv, manual run) + Run history
- [x] K7. `docs/AUTOMATION.md` (icraçı qoşmaq)

### J — Security & Stability
- [x] J1. Qraf build-inin vaxt/CPU limiti yoxdur və dayandırıla bilmir: DB bağlantısı itəndə də CPU-bound build davam edir,
  graceful shutdown onu gözləyir (2026-12-03 M5: yetim server SIGTERM-dən sonra 12 s+ cavab vermədi, SIGKILL lazım oldu,
  39 dəq ~90% CPU). Lazımdır: build-ə deadline (`fullrepo.graph.max-build-ms`), linkləmə dövrəsində cancellation yoxlaması,
  shutdown-da build-i ləğv etmək, ardıcıl DB xətalarında backoff. Test: uzun build zamanı SIGTERM → server limit daxilində çıxır.
- [x] J2. Rust linker-i `Cargo.toml`-u hər istinadda yenidən parse edirdi (kvadratik CPU, J1-dəki yükün səbəbi) —
  parse nəticəsi məzmun hash-i ilə keşlənir (2026-12-03).

- [x] J3. PAT (`Bearer fr_`) autentifikasiyası hər sorğuya ~70 ms əlavə edir (M5 ölçməsi: `graph/map` p50 JWT ilə ~11 ms,
  PAT ilə 72–79 ms) — MCP və CLI-nin hər çağırışına təsir edir. Səbəb və həll (məs. doğrulanmış token-in qısa müddətli keşi,
  ləğvdə dərhal invalidasiya) ayrıca qiymətləndirilməlidir. **Həll (2026-12-04):** uğurlu bcrypt yoxlaması
  `SHA-256(token) → saxlanmış hash` kimi prosesdə yadda saxlanır (məhdud, icazə saxlamır); revocation, expiry və lineage
  hər sorğuda DB-də yoxlanır. PAT p50 64.2 → 1.3 ms, p95 65.1 → 1.6 ms (JWT 0.6 ms).
- [x] J4 (audit, 2026-12-04). Təsdiqlənmiş və düzəldilmiş: task integrations (server üzrə, credential saxlayır) hər
  autentifikasiyalı istifadəçiyə açıq idi — yaratmaq/dəyişmək/silmək və header sirlərini oxumaq; `fetch-tasks` daxili
  ünvanlara sorğu göndərə bilirdi (SSRF). İndi yalnız platform admin (siyahı hamıya, header dəyərləri gizli), fetch
  webhook-ların outbound qaydası ilə. Backup/restore real testi (`tests/backup.rs`: işləyən serverdə `pg_dump` + blob kopyası,
  bərpadan sonra commits/tree/search/graph/blob eyni, push işləyir); tapıntı: prod backup-ları yalnız SQL idi, blob
  volume-u yox — prosedur `deploy/README.md`-də. Yoxlanıb, problem tapılmadı: webhook-lar (SSRF resolver, HMAC, retry,
  lease, GUID), repo handler-lərinin icazə yoxlamaları, qlobal route-lar, task token scope-u, paralel push/pack/GC/MCP
  rate limit, J1 build deadline-ları.

### L — Installer (təxirə salınıb: hələ yerləşdirmə yeri yoxdur)

### M — Repository Map & Code Dependency Graph (plan: `docs/AI-NATIVE-MN-PLAN.md`)
- [x] M1 lexer + blob faktları, M2 resolver + incremental qraf, M3 REST, M4 MCP (35 tool)
- [x] M4 web panellər (brauzerdə yoxlanıb), M5 dəqiqlik + resurs + AI agent benchmark (`benchmarks/graph/results/2026-12-03/FINAL.md`)

### M backlog (M5 ölçmələrindən; sahib qərar verənə qədər edilmir)
- **Q-də edildi:** JSX, parametr tipləri, PHP `use Trait;`, glob/re-export, builtin/std, lexical scope, öz class, PHP closure,
  namespace relink, generated fayllar. **Qalır:** dəyər istinadları (`P.x`, `request.form`), partial qraf davranışı, web Impact
  siyahısı, PAT latency.
- Recall: `exact`/`resolved` recall 4–54% (M5 judging). Səbəblər: TSX elementləri atributla çıxarılmır (TS buraxılmaların ~56%-i),
  dəyər istinadları (`P.x`, `request.form`) və parametr tipləri (PHP/Rust/C#), PHP `use Trait;`, glob/eyni namespace istinadları.
- Precision (yalnız gizli səviyyələr): `candidate` 52.6%, `ambiguous` 3.4%, dinamik 42.9%. Səbəblər: builtin/std/global helper-lər
  (`config()`, `app()`, `current_dir`) ad üzrə bağlanır, lexical scope (parametr, closure, lokal dəyişən) nəzərə alınmır, öz class-ın
  metodu üstün tutulmur, PHP `$f = fn..; $f()` dinamik sayılır (PHP dinamik işarələrin 82%-i).
- Incremental performans: PHP replay-də hər commit 2295 faylın ~2082-ni yenidən bağlayır (namespace dəyişəndə dilin bütün namespace-li
  faylları relink olunur); default-tip builder search indeksini gözləmədən partial qraf saxlayır (30 build-dən 8-i incremental).
- Generated/build fayllarının indeksdən çıxarılması — universal, konfiqurasiya edilə bilən qayda kimi (sahib: sonra).
- Web: PR Impact paneli çox dəyişikliklə uzun siyahı göstərir (yığmaq/limit).
- PAT latency → J3.

### N — Incremental AI Context (plan: `docs/AI-NATIVE-MN-PLAN.md`)
- [x] N2 freshness (stateless, client hash-ləri), N3 `knownHash` + `/context/changes`, N4 budget paketi + `taskRef`, N5 MCP (38 alət) + K3 şablonları, N7 məqsədyönlü ölçmə
- [—] N1 entry sxemi, N6 web: ləğv edildi (sahibin 7-ci qərarı: agent yaddaşı/checkpoint/keş AI Hub-dadır)

### O — Compact Context & Batch Reads (müqavilə: `docs/AI-NATIVE-O-CONTRACT.md`)
- [x] MCP alətlərinin auditi, kompakt cavablar (`list_commits`, `get_commit`, `get_tree`, `search`, qraf simvolları), `get_tree` səhifələmə,
  `compare.paths`, `read_files` (batch fayl/aralıq/simvol), əvvəl/sonra ölçmə

### P — Agent-friendly Discovery (müqavilə: `docs/AI-NATIVE-P-CONTRACT.md`)
- [x] 39 MCP alətinin ad/təsvir/sxem auditi: təsvirlər məqsəd + oxşar alətdən fərq + məhdudiyyət, "ilk çağır" əmrləri çıxarıldı,
  təsvirsiz parametrlərə (ref, kursorlar, filtr dəyərləri, default-lar) qısa izah, `initialize` instructions məqsəd üzrə alət xəritəsi;
  yeni alət, discovery sistemi, skill registry yoxdur

### Q — Search & Graph Quality (müqavilə: `docs/AI-NATIVE-Q-CONTRACT.md`)
- [x] precision (lokal adlar, növ uyğunluğu, eyni fayl, dilin adları, qualified yollar, deklarasiyalar), dinamik işarələr
  (PHP closure, sabit `getattr`), recall (re-export-lar, base class/`impl` metodları, JSX, parametr tipləri, `Type::new`,
  PHP trait), dəqiq relink (dəyişən tərif adları, namespace işarələri), `.gitattributes` `linguist-generated` qaydası;
  məqsədyönlü ölçmə `benchmarks/graph/results/2026-12-04-q/`; Java analizatoru, TS default export və parametr
  property-ləri, nested tiplər, config dəyişikliyində dəqiq relink; Next.js/Angular/Java yoxlaması və real commit replay

### Sonra / bəlkə heç vaxt
- [ ] Full Project Snapshots (DB schema, seed, storage, env)

**Sıra:** A → B → C → D → E → F → G → H. I paralel gedə bilər (server-dən asılı deyil).

## 8. Cari vəziyyət (yenilə)

- 2026-12-04: **Yekun release prod-a deploy olundu** (`ed24115`, migrasiya 15). Workspace 542/542, contract 234/234, MCP 39/39. [Yekun hesabat](FINAL-RELEASE-REPORT.md).

- 2026-12-02: plan yazıldı.
- 2026-12-02: **A (A1–A4) bitdi.** Müqavilə: `docs/AI-NATIVE-A-CONTRACT.md`. Migrasiya
  `0005_agent_audit` (token `kind`/`agent`, `fullrepo_audit_events`), `audit.rs` (yazıcı,
  middleware: 403 → blocked, AI read/failed; `GET /api/repositories/{key}/audit` və `/audit/summary`),
  hook-lar: push, commit.create, branch/tag create/delete, merge, token.create/revoke.
  Web: repo tab "AI activity" (`:repo/activity`), Task Token formasında kind/agent.
  Testlər: server testləri hamısı keçir, contract 179/179, clippy təmiz, web build/lint təmiz.
  Brauzerdə əl ilə yoxlanmayıb. UI ingiliscədir (mövcud UI ilə uyğun).
- Qeyd: push artıq hər dəfə dəyişən path-ları hesablayır (audit-də `paths` sayı üçün), əvvəl
  yalnız Protected Paths aktiv olanda hesablanırdı.
- 2026-12-02: **B bitdi (B4-ün OAuth hissəsi qalır).** Müqavilə: `docs/AI-NATIVE-B-CONTRACT.md`
  (B5 = sahibin əlavə tələbləri + Keycloak checklist). `/mcp` server daxilində, stateless Streamable
  HTTP, protokol 2025-06-18 (+2025-03-26, 2025-11-25). 9 read-only tool, tool reyestri
  (`src/mcp/tools.rs`), hər tool mövcud REST handler-dən daxili dispatch ilə keçir (eyni icazə).
  Auth: `Bearer fr_` (yeni, REST-də də), Basic, JWT; MCP audience yalnız `/mcp`-də.
  RFC 9728 metadata + `WWW-Authenticate resource_metadata`. Limitlər konfiqurasiya olunur
  (`fullrepo.mcp.*`), rate limit PostgreSQL-də (`0006_mcp_call_windows`). Audit: hər çağırışa bir `mcp.call`.
  Testlər: server 174/174, contract 190/190, CLI 160/160, clippy təmiz, web build/lint təmiz.
  Real client: MCP Inspector CLI (9 tool + negativ hallar) və Claude Code — Claude SQL injection-u
  MCP ilə tapdı. claude.ai/ChatGPT test olunmayıb (OAuth üçün Keycloak dəyişikliyi + deploy lazımdır).
- 2026-12-02: **B4 OAuth bitdi.** JWT `/mcp`-də yalnız MCP audience + `mcp:tools` scope ilə
  (yoxdursa 403 `insufficient_scope`); API audience `/mcp`-də, MCP audience REST-də rədd olunur.
  Protokol versiyaları bir cədvəldə. Testlər: Rust workspace 338/338, contract 190/190.
  Keycloak (realm iso, 26.8.2, RFC 8707 flag-i aktiv deyil): optional scope `mcp:tools` + Audience
  mapper (`https://fullrepo.iso.com.az/mcp`); confidential client-lər `fullrepo-mcp-chatgpt`,
  `fullrepo-mcp-claude` (PKCE S256, yalnız code flow); anonim DCR bağlı qalır.
  Prod deploy: `/srv/fullrepo` (backup `backups/*-pre-mcp.sql.gz`, rollback image `fullrepo:prev`).
  Real test: ChatGPT (Plugins → Add MCP server, OAuth, static client) — list_repositories, get_tree,
  list_commits, read_file prod audit-də `allowed`. claude.ai test olunmayıb.
  Qeyd: OAuth çağırışları audit-də `human` kimi yazılır (token şəxsi hesabındır).
- 2026-12-02: OAuth ilə gələn MCP çağırışları `ai` kimi yazılır, agent = token-in `azp`-i
  (məs. `fullrepo-mcp-chatgpt`).
- 2026-12-02: **C bitdi.** Müqavilə: `docs/AI-NATIVE-C-CONTRACT.md`. Migrasiya `0007_findings`
  (findings, reporters, events), `src/findings.rs`, re-check hook (push/commit/merge → `needs_recheck`,
  `line_merge::line_changes` ilə sətir üst-üstə düşməsi), 5 MCP tool (ilk write tool-lar, `write_enabled`),
  web Findings tab + detal + blob banner. Testlər: contract 201/201, workspace keçir.
  Prod-a deploy olundu (backup `*-pre-findings.sql.gz`). Real test: ChatGPT `report_finding` →
  finding #1, `ai`/`fullrepo-mcp-chatgpt`, web-də göründü.
  Qalıb: PR paneli (PR UI yoxdur); "AI bloklayan finding-i bağlaya bilməz" prod-da canlı yoxlanmayıb
  (testlərdə var).
- 2026-12-02: **PR web UI** (siyahı, yaratma, detal: diff, merge analizi, merge/close/reopen, findings
  paneli + bloklayan finding xəbərdarlığı; merge hələ bloklanmır — E3).
- 2026-12-02: **D bitdi.** Müqavilə: `docs/AI-NATIVE-D-CONTRACT.md`. Migrasiya `0008_docs`, `src/docs.rs`
  (versiyalar, `baseVersion` → 409, path bağlama → default branch dəyişəndə outdated, context 6 bölmə,
  arxiv, silmə yoxdur), 5 MCP tool (`get_project_context`, `list_docs`, `read_doc`, `write_doc`,
  `mark_doc_outdated`), web Docs tab + Context səhifəsi. Testlər: workspace 354/354, contract 203/203.
  Prod-a deploy olundu (backup `*-pre-docs.sql.gz`, migrasiya 8). ChatGPT ilə canlı test hələ edilməyib.
- 2026-12-03: Docs web səhifələri boş açılırdı (`DocsLayout` repo kontekstini ötürmürdü) — düzəldildi.
- 2026-12-03: **E bitdi.** Müqavilə: `docs/AI-NATIVE-E-CONTRACT.md`. Migrasiya `0009_repo_rules`
  (qaydalar + PR approvals), `src/rules.rs`: 7 qayda (`blocked_paths`, `protected_paths`, `branch_review`,
  `secret_scan`, `commit_task_reference`, `ai_changes_human_approval`, `findings_block_merge`), hamısı
  default söndürülü; push / web commit / branch merge / PR merge eyni evaluator-dan keçir → 403
  `rule_violation`. PR approvals (müəllif və AI təsdiq edə bilməz, yeni push köhnə təsdiqi etibarsız edir),
  `/checks`. MCP: `get_rules`, `get_pull_checks`. Web: Settings → Rules, PR-da Checks + Approve.
  Testlər: workspace 377 (3 flaky yenidən keçdi), contract 206/206.
- 2026-12-03: **F bitdi.** Müqavilə: `docs/AI-NATIVE-F-CONTRACT.md`. Migrasiya `0010_task_workspace`
  (token-də `task_ref`, `task_branch`, `finished_at`, `finish_status`). `taskRef` → `ai/<taskRef>`
  branch-ı (yaradılır və ya yenidən istifadə olunur); belə token yalnız öz branch-ını dəyişə bilər
  (403 `task_branch_only`). Finish → Reports-da hesabat səhifəsi (yeni versiya), token ləğvi,
  `task.finished` webhook. `/tasks`, `/tasks/{taskRef}` (token-lər, dəyişən fayllar, bloklananlar,
  findings, PR-lar, hesabatlar). MCP: `get_task_scope`, `finish_task`, `get_task` (24 tool).
  Web: Tasks tab + detal, Task Token formasında taskRef/from və Finish.
  Testlər: workspace keçir (2 köhnə binary testi yenidən keçdi), contract 207/207.
- 2026-12-03: F prod-da canlı yoxlandı (task token → `ai/TEST-1`, `main`-ə yazma 403, finish → report, ChatGPT `get_task`).
- 2026-12-03: **G bitdi.** Müqavilə: `docs/AI-NATIVE-G-CONTRACT.md`. `GET /stats` (dövr üzrə commit insan/AI,
  PR, findings, docs, task-lar, bloklananlar — mövcud cədvəllərdən), `POST /reports` → Docs `reports` səhifəsi;
  rəqəmlər migrasiya `0011_report_stats` ilə səhifə/versiya yanında saxlanılır, docs API ilə dəyişdirilmir.
  MCP: `get_repo_stats`, `write_report` (26 tool). Web: "Numbers (computed by FullRepo)" kartı, "New report".
  Əlavə: Branches səhifəsində Delete düyməsi. Testlər: workspace 389/389, contract 210/210.
- 2026-12-03: **H bitdi.** Müqavilə: `docs/AI-NATIVE-H-CONTRACT.md` (+ sahibin texniki tapşırığından Addendum).
  Migrasiya `0012_search` (`pg_trgm`, `fullrepo_search_blobs`, `fullrepo_search_symbols`), `src/search.rs`:
  fon indeksatoru (push-u bloklamır, köhnə blob-ları da avtomatik indeksləyir; binary / >1 MiB indekslənmir),
  `GET /search` (9 tip, exact/partial/case/regex, ref/branch/path/ext filtrləri, pagination, statement_timeout,
  audit-də sorğu mətni yoxdur), `GET /outline`, `read_file` `startLine`/`endLine`. MCP: 28 tool.
  Web: Search tab, Cmd/Ctrl+K (və `/`) quick search, fayl görünüşündə Outline. `docs/MCP.md` yenidən yazıldı,
  `contract-tests/API.md` yeniləndi. Testlər: server 238/238, contract 211/211, perf 3000 faylda 29–37 ms.
  Deploy-da yoxla: prod Postgres-də `pg_trgm` extension-u yaradıla bilir (postgres:15 image-də var).
  Qeyd: `cargo test --workspace`-də `merge_golden` və `server_known_pack_fixture_decodes` paylaşılan target-dakı
  köhnə binary səbəbindən düşür (paket səviyyəsində keçir) — H ilə əlaqəsi yoxdur.
- 2026-12-03: **I bitdi.** Müqavilə: `docs/AI-NATIVE-I-CONTRACT.md`. Server dəyişmədi. Core: `oplog` (jurnal, index surəti,
  undo-nun özü də jurnallanır), `fr save`, `fr changes`, `fr undo`. Remote: `fr sync`, `fr whoami`, `fr doctor`,
  `fr task start|status|finish` (`.fullrepo/task.json` 0600, aktiv olanda bütün remote əmrlər task token-i istifadə edir).
  Testlər: workspace 420/420 (təmiz debug target), contract 219/219 (`smart_remote` daxil), clippy təmiz.
- 2026-12-03: **H yoxlaması bitdi** (sahibin siyahısı). Coverage açıq göstərilir (`index.skipped`, `skippedPaths`, web
  xəbərdarlığı, outline status); regresiya testləri: köhnə nəticə qalmır (silmə/rename/branch), restart-dan sonra indeks
  davam edir (batch atomikdir), oxuma icazəsi `read_file`/`get_tree` ilə eynidir (Protected Paths yalnız yazmanı bloklayır),
  prod PG 17.10-da `pg_trgm` işləyir. Snapshot/coverage cache: 50k fayl / 10 istifadəçi p95 3.7 s → ~50 ms. Disk ~3x xam
  mətn. Disk optimallaşdırması ölçüldü (−5%) və atıldı. Rəqəmlər: `docs/AI-NATIVE-H-CONTRACT.md` → Verification benchmark.
- 2026-12-03: **K bitdi.** Müqavilə: `docs/AI-NATIVE-K-CONTRACT.md`. Migrasiya `0014_automations` (0013 H footprint üçün
  ayrılıb), `src/automations.rs` (+ `automations/`): öz cron parser-i (5 sahə), timezone PostgreSQL-in IANA datası ilə
  (yeni asılılıq yoxdur), scheduler (`tick`, downtime-dan sonra backlog yoxdur, açıq run varsa `skipped_runs`), PR
  açıldı/yeniləndi və push trigger-ləri (dedup), atomik claim, lease + heartbeat, timeout/retry (3 cəhd → `failed`),
  queue TTL (`no_agent`), nəticələrin yoxlanması (yalnız eyni token-in run zamanı yaratdığı findings/docs/reports),
  webhook `automation.run.pending|finished`, 3 MCP tool (31 tool). Web: Settings → Automations, Automations tab (run
  history), PR-da "Automated reviews". `docs/AUTOMATION.md`, `docs/MCP.md` yeniləndi.
  Testlər: workspace 424/424, contract 226/226, clippy təmiz, web build/lint təmiz. Brauzerdə yoxlanmayıb.
  Məlum məhdudiyyət: PR/push trigger-i commit-dən sonra yazılır; server tam o anda çöksə həmin trigger itə bilər.
- 2026-12-03: **H bağlandı.** Snapshot cache weighted LRU oldu: giriş sayı (16) + təxmini bayt (128 MiB) + aktiv sorğuların
  saxladığı snapshot-lar + paralel build semaforu (4); limitdən böyük snapshot cache-ə düşmür; metrics
  `GET /api/admin/search/snapshot-cache` (yalnız platform admin). Regression yoxdur; ən pis ssenaridə (50k fayl × 32 commit,
  16 istifadəçi) cache 128 MiB-da qaldı, RSS pik 326 MiB. Testlər: workspace 436/436, contract 226/226, clippy təmiz.
  Konfiqurasiya: `deploy/README.md` → Smart Search.
- 2026-12-03: **H + I + K prod-a deploy olundu** (image `d61943a`, rollback `fullrepo:prev` = `0b0c6cc`). Migrasiyalar 0012,
  0014 tətbiq olundu, `pg_trgm` 1.6. Backup: yalnız `backups/*-pre-search-automation.sql.gz` saxlanılır (köhnələr silindi,
  sahibin istəyi: backup/image zibili yığılmasın — hər deploy-da yalnız sonuncu backup və bir `prev` image qalsın).
  İndeksator prod-da mövcud 9 768 blob-u fonda indeksləyir (xəta yoxdur, server RAM ~40 MiB).
- 2026-12-03: L (installer) təxirə salındı. M + N planı yazıldı: `docs/AI-NATIVE-MN-PLAN.md`, sahibin 6 suala cavabını gözləyir.
- 2026-12-03: **M round 1 bitdi** (`main`-də, prod-a deploy olunmayıb). Migrasiya `0015_graph`, `src/graph/`: analizatorlar
  (PHP, TS/JS, Rust, Python, C#), blob faktları (`fullrepo_graph_facts`), commit qrafı tam + incremental
  (`fullrepo_graph_snapshots`, incremental == full testi), fon worker-i (default branch), weighted LRU, REST `/graph/*`,
  4 MCP tool (cəmi 35). Review zamanı düzəldildi: xarici import-un adı guess almır, Rust multi-bin / auto-target root-lar,
  tanınmayan receiver-ə guess yoxdur, candidate layihə root-undan çıxmır. Testlər: server hamısı keçir (graph_map 16,
  lang 43), contract 233/233, clippy təmiz.
- 2026-12-03: **M4 + M5 + J1 bitdi** (`main`, deploy olunmayıb). Yekun: `benchmarks/graph/results/2026-12-03/FINAL.md`.
  `resolved` precision 100% (6 layihə), recall 4–54%; incremental == full (real replay); agent: graph 5/5 vs search 4/5, xərc eyni.
  Testlər: workspace 508/508, contract 233/233. Backlog: "M backlog", J3.
- 2026-12-03: **N bitdi və qəbul edildi** (`main`-də, deploy olunmayıb). Müqavilə: `docs/AI-NATIVE-N-CONTRACT.md`. Migrasiya yoxdur.
  `src/context.rs`: `GET /context/files` (budget paketi, `taskRef`), `GET /context/changes` (delta + symbol delta + impact),
  `POST /context/freshness`; `/content` `knownHash`/`If-None-Match` → 304 + `ETag`. MCP: `get_code_context`, `get_changes_since`,
  `check_freshness`, `read_file.knownHash` (38 alət). Agent yaddaşı/checkpoint FullRepo-da yoxdur (qərar 7).
  Ölçmə: `benchmarks/context/results/2026-12-03/RESULTS.md`.
- 2026-12-03: N qəbulundan sonra: symbol hash-i daxili girintini saxlayır (Python blok dəyişiklikləri hash-i dəyişir, testlə
  yoxlanıb); `get_changes_since` simvola düşməyən dəyişiklikləri `outsideSymbols` aralıqları ilə qaytarır. Testlər: server 337/337,
  contract 234/234, clippy təmiz. Ölçmə təkrarlanmadı.
- 2026-12-03: **O bitdi və qəbul edildi** (`main`-də, deploy olunmayıb). Müqavilə: `docs/AI-NATIVE-O-CONTRACT.md`. MCP 39 alət.
  Ölçmə: `benchmarks/mcp/results/2026-12-03/RESULTS.md` (`list_commits` −94%, `get_tree` −48%, `get_commit includeFiles:false` −93%).
- 2026-12-03: O qəbulundan sonra: client yoxlaması (çıxarılan sahələrdən asılı client yoxdur, legacy rejim yaradılmadı), MCP format
  dəyişiklikləri sənədləşdirildi; `read_files` kəsmədən sonra sıranı qoruyur, ilk sətri sığmayan element `omitted`, `maxBytes` tavanı
  başlıqlar üçün yer saxlayır, Rust `Type.method`. Ölçmə təkrarlanmadı.
- Növbəti addım: M + N + O deploy-u sahibin təsdiqi ilə.

## 9. İş qaydası

- Opus planlayır və review edir. Implementasiya Codex (gpt-6.2-sol, medium) + Sonnet 5.5 (medium) arasında bölünür.
- Hər modul: DB migrasiya → server API → contract test (`contract-tests/`) → web UI → MCP tool-lar.
- UI və sənəd dili: Azərbaycan dili (kod/API adları ingiliscə).
- 2026-12-04: **P hazırdır**, `main`-ə merge olunub (876df59), deploy olunmayıb; `list_commits` `branch` verilməsə repozitoriyanın default branch-ı. Müqavilə: `docs/AI-NATIVE-P-CONTRACT.md`. 39 alətin
  təsvir/sxem auditi, `instructions` məqsəd üzrə alət xəritəsi, "ilk çağır" əmrləri çıxarıldı, yeni alət yoxdur.
  `tools/list` 49.4 → 51.1 KB. Testlər: server 342/342, contract 234/234, clippy və fmt təmiz.
- 2026-12-04: **J (J3 + J4) tamamlandı**, `main`-ə merge olunub, deploy olunmayıb. Testlər: workspace 542/542, contract 234/234. PAT latency 64 → 1.3 ms;
  task integrations yalnız admin + SSRF qorunması; real backup/restore testi və backup proseduru.
- 2026-12-04: **Q tamamlandı**, `main`-ə merge olunub, deploy olunmayıb. Əlavə: Java analizatoru (gson importları
  1147/1147), TS default export (Next.js commerce call 58 → 91), constructor parametr property-ləri (Angular type 40 → 59),
  nested tiplər, config edit-i yalnız linker-in oxuduğu hissə dəyişəndə relink; real commit replay Slim 20 commit:
  linklənən fayl 2000 → 66, incremental = full. Testlər: workspace 540/540, contract 234/234, clippy və fmt təmiz.
  İlk hesabat:
  `docs/AI-NATIVE-Q-CONTRACT.md`. M5 judged "wrong" sətirlərin hamısı aradan qalxdı (flask/ripgrep/fullrepo-cli);
  resolved: flask 195 → 550, ripgrep 608 → 1854, fullrepo-cli 1967 → 4588; 140 yeni resolved nümunəsində səhv yoxdur.
  Namespace üzrə toplu relink çıxarıldı; `.gitattributes` `linguist-generated` qrafdan və code/symbol axtarışından çıxarır.
  Testlər: server 354/354, digər crate-lər 182/182, contract 234/234, clippy və fmt təmiz.
