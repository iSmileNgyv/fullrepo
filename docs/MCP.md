# FullRepo MCP

## /mcp nədir

`/mcp` FullRepo serverinin daxilindəki MCP (Model Context Protocol) endpoint-idir. Transport: stateless
Streamable HTTP (`POST /mcp`, hər sorğuya JSON cavab, sessiya və SSE yoxdur; `GET`/`DELETE` 405 qaytarır).

- `initialize` klientin dəstəklənən versiyasını qaytarır, digər hallarda `2025-06-18` seçir.
  Dəstəklənməyən və ya yanlış `MCP-Protocol-Version` header-i 400 qaytarır. Header göndərilmədikdə
  `2025-03-26` rejimi işləyir. [Dəstəklənən versiyalar](AI-NATIVE-B-CONTRACT.md#oauth-readiness-and-transport)
- `Accept` header-i JSON-u istisna edirsə 406 qaytarılır; header yoxdursa və ya JSON-u icazə verirsə (məs. `application/json, text/event-stream`) işləyir.
- Yazma alətləri üçün server müvafiq REST icazələrini yoxlayır.
- İcazələr REST API ilə eynidir: alət köhnə HTTP handler-lərdən keçir, token görə bilmədiyini MCP də göstərmir.
- Hər `tools/call` auditə yazılır (`mcp.call`) və repozitoriyanın "AI activity" səhifəsində görünür.
  Faylın məzmunu və patch-lər auditə düşmür.

## Alətlər

Cəmi 45 alət (runner-lər açıq olduqda 78: S3 workspace, S3.1 native, S4 brauzer alətləri, O1–O3 toplu alətlər və brauzer handoff ilə). Bütün alətlər `repo` arqumenti ilə repozitoriyanı seçir (`list_repositories`, `get_task_scope`,
`finish_task` istisnadır); `repo` `list_repositories`-dəki `key`-dir. `ref` (və `list_commits`-in `branch`-ı)
verilməsə repozitoriyanın default branch-ı götürülür. Yazma alətləri `readOnlyHint: false` ilə işarələnir və REST ilə eyni icazə/qayda yoxlamalarından keçir.

**Alət seçimi (P).** `initialize` cavabındakı `instructions` alətləri məqsəd üzrə qruplaşdırır (icmal, axtarış, kod oxuma,
əlaqələr, tarixçə, "son baxışdan bəri", qaydalar və review-lar, findings, docs/hesabatlar, task token, automation). Bu seçimdir,
məcburi ardıcıllıq yoxdur: AI tapşırığa uyğun aləti özü seçir. Alət təsvirləri əvvəlcə nə üçün olduğunu, sonra oxşar alətdən
fərqini ("bütöv simvol üçün `read_files`", "patch üçün `compare`") və məhdudiyyətləri deyir. Səhifələmə kursorları, filtr
dəyərləri və default-lar parametr təsvirlərindədir. Ayrıca discovery aləti yoxdur: `tools/list` + `instructions` kifayətdir.

**Eksperimental (default söndürülüb).** `FULLREPO_RUNNERS_ENABLED=true` olduqda əlavə 20 alət gəlir (runner, workspace, fayl,
execution, dəyişiklik və commit, image probe): [aşağıda](#workspace-və-icra-s3-eksperimental); tam müqavilə
[AI-CODING-S3-REPORT.md](AI-CODING-S3-REPORT.md#mcp-tool-contracts). Söndürülmüş halda bu alətlər, route-lar və cədvəllər yoxdur.

### Repo

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `list_repositories` | - | Əlçatan repozitoriyaların siyahısı. |
| `get_tree` | `repo`, `ref?`, `path?`, `offset?` | Bir qovluğun elementləri, bir səviyyə (bir çağırışda 1000 element; davamı `nextOffset` ilə). Elementlərdə `url` yoxdur (REST-də var), qovluqlarda `blobHash` yoxdur. |
| `read_file` | `repo`, `path`, `ref?`, `startLine?`, `endLine?`, `knownHash?` | Faylın mətni (256 KiB-a qədər, binar fayl üçün yalnız ölçü). `startLine`/`endLine` (1-dən, hər ikisi daxil) yalnız lazım olan sətir aralığını oxuyur. `structuredContent`: `{path, ref, commit, size, truncated, binary, content, hash}`; aralıq verildikdə əlavə `startLine`, `endLine`, `totalLines`. Binar faylda `binary: true`, `content: null`. `knownHash?`: əvvəl alınmış `hash` eynidirsə məzmun qaytarılmır: `{path, ref, commit, hash, unchanged: true}`. |
| `list_commits` | `repo`, `branch?`, `fromCommit?`, `limit?`, `includeFiles?` | Branch üzrə commit tarixçəsi (`limit` 1-100). Commit-lərin bütün ağac xəritəsi (`files`) yalnız `includeFiles: true` ilə gəlir; null sahələr atılır. |
| `get_commit` | `repo`, `ref` (və ya köhnə alias `id`), `patch?`, `includeFiles?` (default `true`; `false` ağac xəritəsini atır) | Bir commit; `ref` branch, tag və ya commit ID ola bilər; `patch: true` ilə diff də. |
| `compare` | `repo`, `base`, `head`, `patch?`, `paths?` | İki ref arasında fərq. `paths` (fayl və ya qovluq) yalnız onların dəyişikliyini və patch-ini qaytarır. |
| `list_branches` | `repo` | Branch-lar və tip commit-ləri. |
| `list_pulls` | `repo`, `status?` (open, closed, merged), `limit?`, `offset?` | Pull request-lər. |
| `get_pull` | `repo`, `id` | Bir pull request-in təfərrüatı. |
| `get_pull_checks` | `repo`, `id` | PR-ın merge oluna bilməsi: hər aktiv qayda (keçdi/keçmədi, səbəb) və insan təsdiqləri. AI PR-ı təsdiqləyə bilməz. |

### Kod dəyişikliyi (S1)

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `create_branch` | `repo`, `branchName`, `from?` (branch, tag və ya commit; default: default branch-ın ucu) | Branch yaradır (`create branch` icazəsi). Artıq varsa 409 `branch_already_exists`. |
| `commit_files` | `repo`, `branch`, `expectedParentCommit?`, `message`, `changes` (1-100: `{path, action, content?, oldText?, newText?}`) | Bir atomik commit (`push`). `upsert` bütöv faylı, `edit` yalnız `oldText` → `newText` (faylda dəqiq bir dəfə olmalıdır), `delete` silməni bildirir. Məzmun adi mətndir, Base64 deyil. Branch irəliləyibsə 409 `branch_head_mismatch` + `currentHead`. |
| `create_pull` | `repo`, `sourceBranch`, `title`, `targetBranch?`, `description?` | PR açır. Təsdiq və merge üçün alət yoxdur: insan edir. |

Path qaydaları, repozitoriya qaydaları (secret skanı daxil), task token branch-ı REST ilə eyni kodda yoxlanır. Müqavilə və sınaq:
[AI-CODING-S1-REPORT.md](AI-CODING-S1-REPORT.md). Yeni alətlər mövcud ChatGPT plugin-ində görünmürsə:
[yeniləmə proseduru](AI-CODING-MCP-COMPATIBILITY.md#getting-new-tools-into-an-existing-plugin).

### Workspace və icra (S3, eksperimental)

İstifadəçinin öz runner-ində təcrid olunmuş konteyner: repozitoriyanın dəqiq bir commit-indən başlayır, fayllar redaktə
olunur, əmrlər işlədilir, dəyişikliklər `commit_files` ilə eyni yoxlamalardan keçərək commit olunur. Runner-lər:
[RUNNERS.md](RUNNERS.md).

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `list_runners` | `repo` | Bu repozitoriya üçün öz runner-ləriniz: `status`, `isolation`, `profiles`. |
| `create_workspace` | `repo`, `runnerId`, `ref?`, `profile?` (python, node, rust, php), `ttlMinutes?`, `network?` (`none`/`registries`), `limits?`, `idempotencyKey?` | `ref`-in (default: default branch) fayllarını workspace-ə yazır; `source.commit` dəqiq baza commit-dir. `creating` isə `get_workspace` ilə gözləyin. |
| `get_workspace` | `repo`, `workspaceId` | Status, runner, limitlər, mənbə (`ref`, `branch`, `commit`), son icralar. |
| `list_workspace_files` | `repo`, `workspaceId`, `path?`, `depth?`, `limit?` | Fayl və qovluqlar; ignore olunan qovluqlar (`node_modules` və s.) `ignored: true`, içinə girilmir. |
| `search_workspace` | `repo`, `workspaceId`, `query`, `regex?`, `ignoreCase?`, `path?`, `glob?`, `limit?` | Sətir axtarışı (ignore olunan, binar və 1 MiB-dan böyük fayllar xaric). |
| `read_workspace_file` | `repo`, `workspaceId`, `path`, `startLine?`, `endLine?`, `encoding?` | Mətn (256 KiB-a qədər) və `hash`; binar fayl `encoding: base64` ilə (128 KiB-a qədər). |
| `edit_workspace_file` | `repo`, `workspaceId`, `path`, `edits` (`oldText` → `newText`, dəqiq bir dəfə), `expectedHash?` | Kiçik dəyişiklik bütöv fayl göndərmədən; fayl arada dəyişibsə `conflict`. |
| `write_workspace_file` | `repo`, `workspaceId`, `path`, `content`, `expectedHash?` | Faylı yaradır və ya bütöv əvəz edir. |
| `delete_workspace_file` | `repo`, `workspaceId`, `path`, `expectedHash?` | Bir faylı və ya link-i silir (link-in hədəfini yox); qovluq yox. |
| `read_workspace_files` (O2/O3) | `repo`, `workspaceId`, `files` (1-20: `path`, `startLine?`/`endLine?` və ya native-də `offset?`/`length?` ≤ 128 KiB, `knownHash?`), `maxBytes?` | Bir çağırışla bir neçə fayl. Hər element: `status` `ok` (`content`, `hash`, `size`), `unchanged` (`knownHash` hələ keçərlidir, məzmun yox), `error` (`file_not_found`, `symlink_refused`, `not_a_file`, `not_native`...; digərləri yenə gəlir) və ya `omitted`. Məzmun cəmi `maxBytes`-da bütöv sətirdə kəsilir (`truncated`, `endLine`), qalanları `omitted`. Yalnız oxuyur (`readOnlyHint`). |
| `apply_workspace_changes` (O2/O3) | `repo`, `workspaceId`, `operations` (1-50: `op` `create`/`write`/`edit`/`patch`/`delete`/`move`, `path`, `content?`, `edits?`, `patch?`, `to?`, `expectedHash?`), `dryRun?`, `idempotencyKey?` | Bir çağırışla, bir təsdiqlə bir neçə fayl dəyişikliyi. Əvvəl hamısı yoxlanır (path-lar, bir fayla bir əməliyyat, link-lər, icazələr, hər hash, hər edit və patch): bir problem varsa heç nə dəyişmir, `status: refused`, səbəb hər əməliyyatda. `dryRun` yalnız yoxlayır. Sonra ardıcıl tətbiq olunur, hər biri yalnız faylın hash-i hələ yoxlanılan kimidirsə. **Atomik deyil**: bir əməliyyat uğursuz olarsa qalanları tətbiq olunmur, heç nə geri qaytarılmır, hər əməliyyatın `status`-u (`applied`, `failed`, `unknown`, `not_applied`) dəqiq deyir. `write`, `delete`, `move` üçün `expectedHash` məcburidir. `move` yalnız `fs.move` bildirən native agentlə (köhnə agent və sandbox: `runner_unsupported`). Eyni `idempotencyKey` ilə təkrar ilk cavabı qaytarır, heç nəyi təkrar dəyişmir. |
| `start_execution` | `repo`, `workspaceId`, `command`, `workingDirectory?`, `env?`, `timeoutSeconds?` (1-600), `network?`, `maxOutputBytes?`, `waitSeconds?` (0-20), `idempotencyKey?` | Əmri başladır. `waitSeconds` olmadan dərhal `id` ilə qayıdır; `waitSeconds` ilə əmr bu müddətdə bitərsə nəticəni (`exitCode`, `logTail`) eyni çağırışda qaytarır, bitməzsə `id` və `running` (əmr dayandırılmır). `env` dəyərləri saxlanmır (yalnız adları). `network: registries` yalnız belə yaradılmış workspace-də, icazəli registry-lərə HTTPS. |
| `get_execution` | `repo`, `executionId`, `waitSeconds?` (0-20) | Status, `exitCode`, son çıxış, `networkUsage`. |
| `get_execution_logs` | `repo`, `executionId`, `stream?` (`stdout`/`stderr`), `after?`, `limit?` | Çıxış hissələrlə; `nextAfter` ilə davam. |
| `cancel_execution` | `repo`, `executionId` və ya `batchId` | İcranı və başlatdığı bütün prosesləri dayandırır; `batchId` ilə batch-ı: işləyən addım dayanır, növbəti addımlar başlamır. |
| `run_batch` (O1) | `repo`, `workspaceId`, `steps` (1-20: `command`, `name?`, `workingDirectory?`, `timeoutSeconds?`, `continueOnError?`, `tailLines?` 0-200), `env?`, `maxOutputBytes?`, `waitSeconds?` (0-20), `idempotencyKey` | Əmrləri bir çağırışla ardıcıl işlədir; hər addım adi icradır (öz `executionId`, `exitCode`, `durationMs`, son sətirlər). Uğursuz addım qalanlarını dayandırır (`continueOnError` istisna). Hər addımdan əvvəl icazələr yenidən yoxlanır, hər addım icra limitinə sayılır. `lost`/`interrupted` addım heç vaxt təkrarlanmır. |
| `get_batch` (O1) | `repo`, `batchId`, `waitSeconds?` (0-20) | Batch statusu (`running`, `completed`, `failed`, `cancelled`, `interrupted`) və addımlar (`pending`, `running`, `completed`, `failed`, `cancelled`, `interrupted`, `skipped`). Addımın tam çıxışı: `get_execution_logs`. |
| `get_workspace_changes` | `repo`, `workspaceId`, `diff?`, `paths?` | Baza commit-ə qarşı `added`/`modified`/`deleted`; `diff: true` unified diff (160 KiB-a qədər); `unsupported` link və s. |
| `commit_workspace` | `repo`, `workspaceId`, `message`, `branch?`, `expectedParentCommit?`, `paths?` | Dəyişiklikləri bir atomik commit-lə branch-a yazır (task branch, qorunan path və branch, qaydalar, secret skanı). Branch irəliləyibsə `branch_head_mismatch`. Sonra baza yeni commit olur. |
| `destroy_workspace` | `repo`, `workspaceId` | Konteyneri və bütün faylları silir (`destructiveHint`). |
| `get_image_probe` | `seed` | Klientin alətdən qayıdan şəkli görüb-görmədiyini yoxlayır. |

Bir neçə əmr (yoxlama, build, test, təmizlik) üçün `run_batch`: bir çağırış, bir təsdiq. Qısa tək əmr üçün
`start_execution {waitSeconds}`: bir çağırış. Bir neçə fayl üçün `read_workspace_files` və
`apply_workspace_changes`: hər biri bir çağırış (təfərrüat: [optimization/O2-O3-REPORT.md](optimization/O2-O3-REPORT.md)).

Tipik axın: `list_runners` → `create_branch` → `create_workspace {ref}` → `search_workspace`/`read_workspace_file` →
`start_execution` (testlər) → `get_execution {waitSeconds}` / `get_execution_logs {stream: "stderr"}` →
`edit_workspace_file` → testlər yenidən → `get_workspace_changes {diff: true}` → `commit_workspace {branch}` →
`create_pull` → `destroy_workspace`.

### Öz kompüterinizdə işləmək (S3.1, native, eksperimental)

`fr agent` ilə qoşulmuş cihaz (`FULLREPO_RUNNERS_NATIVE_ENABLED=true` olmalıdır): `list_runners` onu `kind: "native"` və
paylaşdığı `projects` (hər birində `write`, `exec`, `pty`) ilə göstərir. `create_workspace {runnerId, project}` həmin
qovluğun özündə **sessiya** açır (heç nə köçürülmür; default 480, maksimum 10080 dəqiqə); yuxarıdakı fayl alətləri real
fayllarla işləyir, `start_execution` əmri cihazda, cihaz istifadəçisinin hüquqları ilə işlədir (**sandbox deyil**; yalnız
sahibi `--allow-exec` verdiyi layihədə). `destroy_workspace` sessiyanı bitirir, fayllar qalır. Tam təsvir və təhlükəsizlik:
[NATIVE-AGENT.md](NATIVE-AGENT.md).

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `start_execution` (native) | yuxarıdakılar + `pty?`, `timeoutSeconds?` (1-86400) | `pty: true`: input qəbul edən terminal. `network` native-də yoxdur (cihazın öz şəbəkəsi). |
| `send_execution_input` | `repo`, `executionId`, `data?`, `signal?` (`interrupt`, `eof`, `terminate`, `kill`) | Terminala mətn yazır (Enter üçün `\n`) və/və ya siqnal göndərir; mətnin özü audit-ə yazılmır, yalnız ölçüsü. |
| `read_execution_output` | `repo`, `executionId`, `stream?`, `offset?`, `length?` (≤128 KiB) | Cihazda saxlanan tam çıxışdan bayt aralığı (axın başına 256 MiB-a qədər, 24 saat); `eof`, `complete`, `size`. |
| `read_workspace_file_range` | `repo`, `workspaceId`, `path`, `offset?`, `length?` (≤128 KiB), `wholeHash?` | İstənilən ölçülü faylın hissəsi (məs. curl-un yazdığı 50 MB cavab); `wholeHash` bütöv faylın hash-i. |

Böyük datanı cihazda emal edin (`curl ... | jq`, skript) və yalnız nəticəni oxuyun. Statuslar: `interrupted` (agent
cihazda dayandırıldı və ya terminal agent-in yenidən başlamasından sağ çıxmadı), `lost` (cihaz söndü), `recovered: true`
(agent yenidən başladıqdan sonra davam edən əmrin nəticəsi). Kəsilmiş əmr heç vaxt avtomatik təkrarlanmır.

### Brauzer (S4, native, eksperimental)

Sahibi layihəni `fr agent share --allow-browser` ilə paylaşıbsa, AI sessiyanın brauzerində (cihazda Playwright Chromium)
lokal veb tətbiqi açır, ona **baxır** və işlədir. Yalnız loopback ünvanları (`localhost`, `127.0.0.1`, `[::1]`) və
sahibin `--browser-origin` ilə icazə verdiyi origin-lər açılır; bu, yönləndirmələr, şəkillər, skriptlər, frame-lər və
WebSocket-lər daxil olmaqla hər sorğuya aiddir. Bütün alətlər `canPush` tələb edir; nəticə yalnız
`content`-dir (mətn + şəkil; `outputSchema` və `structuredContent` yoxdur, S4.0-da ChatGPT-nin modelə göstərdiyi forma).
Tam ekran görüntüləri cihazda qalır. Ətraflı: [NATIVE-AGENT.md](NATIVE-AGENT.md#browser).

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `browser_navigate` | `repo`, `workspaceId`, `url?` \| `reload?` \| `back?` \| `forward?`, `viewport?`, `engine?` (`chromium` default, `firefox`, `webkit`), `waitUntil?`, `screenshot?`, `fullPage?` | Səhifəni açır və ya yeniləyir (kod dəyişikliyindən sonra `reload: true`); HTTP status, yeni konsol xətaları və uğursuz sorğular, istəsəniz şəkil. |
| `browser_screenshot` | `repo`, `workspaceId`, `viewport?` (`desktop`, `tablet`, `mobile`, `WxH`), `fullPage?`, `format?`, hədəf (`selector`, `role`+`name`, `text`...) | Modelin gördüyü şəkil (PNG, böyükdürsə JPEG) və cihazdakı tam faylın yolu. |
| `browser_inspect` | `repo`, `workspaceId`, `mode` (`aria`, `text`, `html`, `layout`), `selector?`, `limit?`, `maxBytes?` | Accessibility ağacı, mətn, HTML və ya layout: qutu, görünmə, başqa elementin altında qalma, daşma, əsas stillər (rəng, fon, şrift), səhifənin üfüqi daşması. |
| `browser_interact` | `repo`, `workspaceId`, `action` (`click`, `fill`, `type`, `press`, `select`, `check`, `scroll`, `wait`...), hədəf, `value?`, `key?`, `screenshot?` | İstifadəçi kimi əməliyyat; yazılan mətn audit-ə yalnız ölçüsü ilə düşür. |
| `browser_console` | `repo`, `workspaceId`, `after?`, `levels?`, `limit?` | Konsol mesajları, tutulmamış xətalar (`pageerror`) və bloklanan keçidlər (`blocked`). |
| `browser_network` | `repo`, `workspaceId`, `after?`, `failedOnly?`, `urlContains?`, `types?`, `headers?`, `bodyOf?`, `maxBytes?` | Sorğular (status, vaxt, xəta); gizli görünən header və query dəyərləri gizlədilir; `bodyOf` bir cavabın mətnini qaytarır. |
| `browser_close` | `repo`, `workspaceId` | Brauzeri bağlayır (sessiya bitəndə və 30 dəqiqə boş qalanda da bağlanır). Handoff zamanı onu ləğv edir və insanın pəncərəsini bağlayır. |
| `browser_request_handoff` | `repo`, `workspaceId`, `url?`, `reason?` (≤ 300 simvol, insana göstərilir), `timeoutSeconds?` (30–1800, default 600) | Brauzeri cihazdakı insana verir (giriş, MFA, CAPTCHA): eyni profil və icazəli origin-lərlə görünən pəncərə açılır. İnsan **Resume AI** və ya **Cancel** basana qədər digər brauzer alətləri `handoff_active` qaytarır. AI heç vaxt parol və ya kod istəmir. |
| `browser_handoff_status` | `repo`, `workspaceId`, `wait?` (0–20 san.) | `waiting`, `resuming`, `resumed` (AI-ın indi olduğu səhifə ilə), `cancelled`, `timed_out`, `failed` və ya `none`. İnsanın yazdıqları, URL-ləri və sorğuları heç vaxt qaytarılmır. Cihazda 0.8.0-dan köhnə agent: `runner_unsupported`. |

Tipik axın: `start_execution` (dev server) → `browser_navigate {url, screenshot: true}` → `browser_screenshot
{viewport: "mobile"}` → `browser_inspect {mode: "layout"}` / `browser_console` / `browser_network {failedOnly: true}` →
`edit_workspace_file` → `browser_navigate {reload: true, screenshot: true}` → yeni şəkillə yoxlama.

Giriş tələb edən səhifə: `browser_navigate {url}` → giriş səhifəsi → `browser_request_handoff {reason: "ProcuraX-a daxil
olun"}` → `browser_handoff_status {wait: 20}` (`resumed` olana qədər təkrar) → `browser_inspect` / `browser_screenshot`
artıq daxil olmuş sessiyada. Ətraflı: [BROWSER-HANDOFF.md](BROWSER-HANDOFF.md).

### Findings

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `report_finding` | `repo`, `ref`, `path`, `category`, `severity`, `title`, `lineStart?`, `lineEnd?`, `rule?`, `description?`, `pullId?` | Konkret problemi fayl və sətirlə bildirir. Təkrar bildiriş dublikat olmur, təsdiq sayılır. `high`/`critical` finding-i AI bağlaya bilməz. |
| `list_findings` | `repo`, `status?`, `severity?`, `category?`, `path?`, `branch?`, `pullId?`, `blocking?`, `before?`, `limit?` (1-200) | Finding-lər, yenidən köhnəyə (`nextBefore` → `before` ilə səhifələmə). `status`, `severity`, `category` vergüllə bir neçə dəyər qəbul edir; `path` `/` ilə bitirsə qovluqdur. |
| `get_finding` | `repo`, `id` | Bir finding, bildirənlər və status tarixçəsi ilə. |
| `confirm_finding` | `repo`, `id` | Özünüz yoxladığınız finding-i təsdiqləyir (bildirən kimi əlavə olunursunuz). |
| `update_finding_status` | `repo`, `id`, `status`, `reason` | Statusu dəyişir (`push` icazəsi). AI blocking finding-i bağlaya bilməz. |

### Docs

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `get_project_context` | `repo` | Komandanın yazdığı layihə konteksti (tanış olmayan repozitoriyada yaxşı başlanğıcdır): overview, architecture, business rules, coding standards, access rules, known issues. |
| `list_docs` | `repo`, `section?` (docs, context, reports) | Aktiv sənədlərin siyahısı. |
| `read_doc` | `repo`, `id`, `version?` | Markdown sənəd, versiya və path bağlamaları ilə. |
| `write_doc` | `repo`, `title`, `content`, `id?`, `section?`, `contextKind?`, `parentId?`, `baseVersion?`, `message?` | Sənəd yaradır və ya yeniləyir (`push`). Yeniləmə üçün `read_doc`-dan `baseVersion` verilir; 409 olarsa yenidən oxuyub birləşdirin. |
| `mark_doc_outdated` | `repo`, `id`, `reason` | Sənədi köhnəlmiş kimi işarələyir (`push`). Nəyin cari olduğunu təxmin etməyin, işarələyin. |

### Rules

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `get_rules` | `repo` | Aktiv qaydalar: bloklanmış və qorunan path-lər, PR tələb edən branch-lar, secret skanı, commit mesajında task referansı, merge şərtləri. Kodu dəyişməzdən əvvəl çağırın. |

### Tasks

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `get_task_scope` | - | Task token üçün: repozitoriya, task referansı, dəyişə biləcəyiniz yeganə branch, yazıla bilən path-lər, merge icazəsi, bitmə vaxtı. Task token olmayanda xəta verir. |
| `finish_task` | `status` (done, failed, cancelled), `summary` | Task-ı bitirir: xülasə hesabat səhifəsi kimi saxlanır, task token ləğv olunur, webhook-lar bildirilir. Yalnız task referansı olan task token üçün. |
| `get_task` | `repo`, `taskRef` | Task-ın repozitoriya tərəfi: branch, token-lər, dəyişən fayllar, bloklanmış cəhdlər, finding-lər, PR-lər, hesabat səhifələri. |

### Checkpoint və handoff (S5)

İstifadəçi istənilən AI klientini seçə bilir (ChatGPT, Claude Code, Codex, Gemini...); növbəti klient köhnə söhbəti görmədən
işi davam etdirir. Checkpoint istifadəçinin özünə məxsusdur (başqası və ya başqa task-ın task token-i 404 alır), dəyişməzdir
və `taskRef` üzrə nömrələnir. `verified` hissəsini server doldurur (branch head, workspace, cihaz, dəyişən faylların
hash-ləri, execution-lar); `summary` AI-nin yazdığıdır (məhdud ölçü, sirr yoxlaması). Söhbət tarixçəsi, sərbəst qeyd və
fayl məzmunu saxlanmır. Müqavilə: [AI-CODING-S5-REPORT.md](AI-CODING-S5-REPORT.md).

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `save_checkpoint` | `repo`, `taskRef` (task token-də özününkü), `expectedVersion` (oxuduğunuz son versiya, ilk üçün 0), `summary` {`objective`, `acceptanceCriteria`, `completed`, `remaining`, `decisions` [{`decision`,`reason`}], `blockers`, `evidence` [{`label`,`ref`}], `nextAction`}, `branch?`, `workspaceId?`, `executionIds?`, `expectedChangesHash?` | Yeni versiya yazır (`push`). Başqa klient arada yazıbsa `checkpoint_conflict`; workspace `expectedChangesHash`-dan sonra dəyişibsə `workspace_changed`; sirr kimi görünən mətn `secret_in_checkpoint`. İşləyən execution özü əlavə olunur. |
| `get_checkpoint` | `repo`, `taskRef`, `version?`, `workspaceId?` | Son (və ya verilən) versiya + indi yoxlanan `freshness`: `verdict` (`current`/`changed`/`unknown`), branch-da sonradan gələn commit-lər, workspace dəyişikliklərinin hash müqayisəsi və fərqli path-lər, hər execution-ın indiki statusu və nə etmək lazım olduğu (işləyirsə izləyin; `lost`/`interrupted` heç vaxt avtomatik təkrarlanmır), checkpoint-dən sonra başlanan execution-lar. `workspaceId` başqa sessiya ilə müqayisə edir (köhnə sessiya bitəndən sonra bərpa). Heç nəyi sıfırlamır, stash etmir, yenidən işə salmır. |
| `list_checkpoints` | `repo`, `taskRef?`, `before?`, `limit?` (1-50, default 20) | `taskRef` olmadan hər task-ın son checkpoint-i; `taskRef` ilə versiyalar (tarixçə), `before`/`nextBefore` ilə səhifələmə. |

**Checkpoint-i tez-tez saxlayın.** Hər mənalı mərhələdən sonra (fayllar yazıldı, test işlədi, uzun əmr başladı) yeni
versiya saxlayın, yalnız işin sonunda yox: klient xəbərdarlıqsız dayana bilər (məsələn, istifadə limiti), və sonuncu
checkpoint nə qədər təzədirsə, növbəti klient o qədər az iş itirir. Hər cavabda `provenance` hansı hissəni kimin
yazdığını deyir: `verified` (server, saxlananda), `summary` (AI, yalnız ölçü və sirr yoxlanılıb), `freshness` (server, indi).

`get_task` cavabında çağıranın son checkpoint-i (`checkpoint`) də var. Checkpoint-lər 90 gün saxlanır.

### Reports

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `get_repo_stats` | `repo`, `from?`, `to?` (UTC, `YYYY-MM-DD`) | Aralıq üzrə statistika. Şərh yazmazdan əvvəl çağırın, yalnız buradakı rəqəmlərdən istifadə edin. |
| `write_report` | `repo`, `from`, `to`, `commentary`, `title?` | Hesabatı saxlayır (`push`). Server statistikanı özü hesablayıb əlavə edir. |

### Automation

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `list_automation_runs` | `repo?`, `status?` (default `pending`), `limit?` | Avtomatlaşdırma run-ları. `repo` verilməsə, oxuya bildiyiniz bütün repozitoriyaların növbəsi (bir agent bir neçə repozitoriyaya xidmət edə bilər). |
| `claim_automation_run` | `repo`, `runId` | Bir `pending` run-ı götürür (`running` olur). Cavabda `instructions`, `context`, `leaseExpiresAt`. Run artıq götürülübsə 409 `run_not_pending`. |
| `complete_automation_run` | `repo`, `runId`, `status` (completed, failed), `summary`, `outputs?`, `error?` | Run-ı bitirir. `outputs`: `{findings, docs, reports}` - yalnız bu token-in run götürüldükdən sonra yaratdığı id-lər. Ətraflı: [AUTOMATION.md](AUTOMATION.md). |

### Search

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `search` | `repo`, `q`, `type?` (`all`, `code`, `path`, `symbol`, `docs`, `commits`, `findings`, `pulls`, `tasks`, `releases`), `ref?`, `mode?` (`text`/`regex`), `case?`, `exact?`, `path?`, `ext?`, `kind?`, `branch?`, `section?`, `limit?`, `offset?`, `context?` | Sürətli dəqiq axtarış. Nəticələr yalnız çağıranın oxuya bildiyi məzmundan ibarətdir və bir ref üçündür (kod/path/symbol üçün). `index.pending > 0` indeksləmənin hələ davam etdiyini və nəticələrin natamam ola biləcəyini bildirir. `index.skipped` üzrə faylların məzmunu axtarılmayıb (`generated`: `.gitattributes`-da `linguist-generated` olan fayllar). Lazım gəlsə, `read_file` istifadə edin. |
| `get_file_outline` | `repo`, `path`, `ref?` | Bir faylın simvolları (ad, növ, başlanğıc sətri) — `read_file` üçün sətir aralığı seçməyə kömək edir; bütöv simvolu `read_files` `symbol` ilə outline-sız oxumaq olar. Nəticədəki `status` faylın indeks vəziyyətini göstərir. |

`search` parametrləri: `q` 1-200 simvol; `mode=regex` yalnız `code` üçün; `case=true` böyük/kiçik hərfi fərqləndirir; `exact=true` tam söz uyğunluğu (simvol və fayl adı üçün bərabərlik); `branch` `commits`, `findings`, `pulls` üçün branch filtri (kod/path/symbol üçün `ref` istifadə olunur); `section` `docs` üçün (docs, context, reports);
`path` prefiks filtri (`src/payments/`); `ext` vergüllə uzantılar (`rs,ts`); `kind` simvol növü (function, method, class,
struct, interface, trait, enum, type, const, module); `limit` 1-100 (`all` üçün hər tip 5); `offset` yalnız tək tip üçün (hər bölmə `{total, offset, limit, hasMore, items}` qaytarır; `all` yalnız ilk səhifəni verir, davamı üçün tək `type` ilə çağırın);
`context` 0-5 sətir. Xətalar: `invalid_regex`, `search_timeout` ("sorğunu daraldın").

### Xəritə və asılılıqlar

Server repozitoriyanın kod xəritəsini və asılılıq qrafını (PHP, TypeScript/JavaScript, Rust, Python, C#) özü qurur; AI model və ya xarici servis istifadə olunmur. Qraf commit üçün qurulur, default branch-ın tip-i üçün arxa planda, digər ref-lər üçün ilk sorğuda. Dörd alət də yalnız oxuyur və limitlərə daxildir.

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `get_repo_map` | `repo`, `ref?`, `path?`, `depth?` (1-4, default 2) | Qovluqlar üzrə icmal: fayl sayı, dillər, simvollar, əsas ixrac olunan adlar, giriş nöqtələri (heç kimin asılı olmadığı fayllar) və qovluqlar arası asılılıqlar. Fayl oxumadan başlamaq üçün. |
| `get_dependencies` | `repo`, `path`, `ref?`, `direction?` (`imports`, `dependents`, `both`; default `both`), `includeCandidates?` | Faylın nəyi import etdiyi və istifadə etdiyi (`imports`, `uses`) və kimin onu istifadə etdiyi (`usedBy`). `direction` istifadə olunmayan yarını atır. |
| `find_references` | `repo`, `path`, `symbol` (ad və ya `Class.method`), `ref?`, `includeCandidates?` | Bir simvolun istifadə yerləri. Faylda eyni adlı bir neçə simvol varsa siyahı ilə rədd edilir (`Class.method` yazın). |
| `get_impact` | `repo`, `ref?`, `paths?` (massiv), `symbol?` (`path#ad`), `base?`, `head?`, `depth?` (1-5, default 2), `includeCandidates?` | Dəyişiklik nəyi poza bilər: `paths`, `symbol` və ya `base`+`head` (commit aralığı; dəyişən sətirlər simvollara uyğunlaşdırılır) verin, tam olaraq birini. `impacted` məsafə, ən zəif əlaqənin `confidence`-i və `via` zənciri ilə. |

**Etibar səviyyələri.** `exact`: statik import mövcud fayla həll olunub. `resolved`: ad import ilə mövcud təyinata bağlanıb (və ya eyni fayl/namespace). `candidate`: adın dildə yeganə təyinatıdır, lakin import ilə bağlanmayıb: **təxmindir, fakt deyil**, yalnız `includeCandidates: true` ilə və `get_impact`-də ayrı `candidates` siyahısında gəlir. Bir neçə təyinat olduqda `ambiguous` (əlaqə yaradılmır), icra zamanı hesablanan import/çağırışlar `dynamic` (əlaqə yaradılmır).

**Kompakt cavab.** MCP cavablarında simvollar öz faylının `path`-ını təkrarlamır; `search` nəticələrində `commit` yalnız yuxarıda bir dəfə verilir. REST cavabları dəyişməyib.

**Əhatə (`coverage`).** Hər cavabda `commit` və `coverage` var: `files`, `analyzed`, `pending` (blob hələ indeksləməyib), `skipped` (binar/çox böyük), `unsupported` (analizatoru olmayan dil), `generated` (`.gitattributes`-da `linguist-generated`), `truncated`, `languages`, `graph` (`ready`/`partial`). Təhlil olunmayan fayl "asılılığı yoxdur" kimi göstərilmir (`analyzed: false`, `reason`). `dynamic` və `notAnalyzed` siyahıları qrafın görmədiyi yerləri göstərir. Qraf qurulanda alət `status: "building"` və bir sətirlik mətn qaytarır: bir neçə saniyə sonra təkrar çağırın (nəticə qismən verilmir). Siyahılar `limit` ilə (default 100) kəsilir, kəsilibsə `truncated` bunu bildirir.

### Incremental kontekst

Dəyişməyən kodu yenidən oxumamaq üçün. FullRepo yalnız commit, blob və symbol hash-lərini hesablayır və nəyin dəyişdiyini deyir; **heç nə saxlamır**: agent checkpoint-i, sessiya, kontekst keşi, oxuma tarixçəsi və agent yaddaşı client-in (məs. AI Hub) işidir. Client aldığı `hash`-ləri və `commit`/`asOf`-u özü saxlayır və sonrakı çağırışda geri göndərir. Alətlər müstəqildir, məcburi ardıcıllıq yoxdur.

| Alət | Arqumentlər | Nə edir |
|---|---|---|
| `read_files` | `repo`, `ref?`, `files` (1-20: `{path, startLine?, endLine?, symbol?, knownHash?}`), `maxBytes?` (default 100000) | Bir çağırışda bir neçə fayl, sətir aralığı və ya simvol (`ad` və ya `Class.method`, outline-sız). `knownHash` eynidirsə məzmun yox, `unchanged`. Məzmun cəmi `maxBytes`-da tam sətirlərdə kəsilir (`truncated`, sığmayanlar `omitted`). Xətalı element (`file_not_found`, `symbol_not_found`, `ambiguous_symbol` + `matches`, `binary`, `too_large`, `not_analyzed`) digərlərini pozmur. Mətn hissəsi: hər element üçün `--- path lines a-b of n hash h` başlığı və xam məzmun. |
| `get_code_context` | `repo`, `ref?`, `paths?` (≤50), `taskRef?`, `budget?` (simvol, default 20000) | Verilən fayllar (və ya task branch-ının dəyişdirdiyi fayllar) üçün server faktları: fayl hash-i, sətir sayı, simvollar aralıq və hash ilə, `imports`/`usedBy` (exact/resolved), açıq findings, bağlı docs, aktiv qayda növləri, project context başlıqları, bir addım qonşuların hash-ləri. `budget` aşılanda əvvəl simvol siyahısı, sonra fayl atılır (`omitted`). |
| `get_changes_since` | `repo`, `since`, `ref?`, `paths?`, `limit?` | `since` commit-indən bəri: dəyişən fayllar (status, hash, sətir sayı, rename), dəyişən/əlavə/silinən simvollar, `outsideSymbols` (heç bir simvola düşməyən dəyişən sətir aralıqları: import-lar, top-level kod — lazım olsa `read_file` `startLine`/`endLine` və ya `compare` ilə oxuyun), təsirlənə bilən fayllar (1 addım), həmin fayllardakı findings və docs, dəyişən qaydalar. `asOf` növbəti `since`-dir. Patch qaytarmır. |
| `check_freshness` | `repo`, `ref?`, `files?` (`[{path, hash}]`), `symbols?` (`[{path, name, hash}]`) | Bildiyiniz hələ doğrudurmu: hər element `fresh`, `changed` (yeni hash və simvolun indiki sətirləri), `deleted`, `moved` (eyni məzmun başqa path-da), `missing`, `not_analyzed`. |

Symbol hash-i simvolun sətirlərindən hesablanır (sətir sonu boşluqları və boş sətirlər atılır, ortaq girinti çıxılır): simvol yerini dəyişəndə, bütövlükdə sürüşəndə və eyni fayldakı başqa funksiya dəyişəndə hash eyni qalır; simvolun daxilində girinti dəyişəndə (məs. Python blokları) hash dəyişir. `read_file`-ın `knownHash` arqumenti eyni prinsiplə işləyir.

## AI necə axtarmalıdır

Server dəqiq və sürətli axtarır, "ağıllı" hissəni (nəyi axtarmaq, sorğunu dəyişmək, nəticələri birləşdirmək) AI edir.
Aşağıdakılar tövsiyədir, məcburi ardıcıllıq deyil.

1. Əvvəlcə `symbol` və `path` ilə axtarın (funksiya, sinif, fayl adı) - ən dəqiq və ucuzdur.
2. Sonra `code` axtarışı. Bir uzun sorğu yerinə bir neçə qısa sorğu və sinonim yoxlayın (`charge`, `payment`, `invoice`).
3. Nəticə çoxdursa `path`, `ext` və ya `ref` ilə daraldın; `search_timeout` alsanız sorğunu daraldın.
4. Böyük faylı bütöv oxumaq əvəzinə `get_file_outline`-dan sətir seçin və ya simvolu `read_files` `symbol` ilə oxuyun.
5. `read_file`-ı `startLine`/`endLine` ilə yalnız lazım olan sətir aralığı üçün çağırın.
   Bütün repozitoriyanı oxumayın: `get_repo_map` → `get_impact`/`get_dependencies` → `read_file` (`startLine`/`endLine`). `candidate` təxmindir; `dynamic` və `notAnalyzed` siyahısındakı fayllarda qrafın görmədiyi asılılıqlar ola bilər.
6. `index.pending > 0` olarsa bir az sonra təkrar yoxlayın; `docs`, `commits`, `findings` axtarışı ilə niyyəti və tarixçəni tapın.

### Səhifələmə və kəsilmə

- `list_commits`: `limit` (1-100, default 30) və `fromCommit`; nəticədəki `nextCursor` növbəti çağırışda `fromCommit` kimi verilir (null = son səhifə).
- `list_pulls`: `limit` (1-100, default 30) və `offset`; nəticədə `totalCount` və `nextOffset` (null = son səhifə).
- `search`: `limit` (1-100) və `offset` (yalnız tək tip üçün); `code` axtarışı faylda ən çox 5 uyğunluq qaytarır (`matchCount` cəmi göstərir), `truncated` nəticənin kəsildiyini bildirir.
- `get_tree`: ən çox 1000 element, kəsilibsə `truncated` və `nextOffset` (növbəti çağırışda `offset`).
- `tools/list` bütün alətləri bir səhifədə qaytarır, `cursor` qəbul etmir.
- Mətn UTF-8 simvolunun sərhədində kəsilir. Yer varsa, JSON mətninə kəsilmə xəbərdarlığı əlavə olunur.
  Kəsilmiş nəticənin `structuredContent` sahəsində `truncated: true`, limiti izah edən `message` və
  kəsilmiş mətni daşıyan `partial` olur. `read_file` fayl metadatasını da saxlayır.

## Autentifikasiya

`/mcp` üçün qəbul olunan etibarnamələr:

- `Authorization: Bearer fr_...` - şəxsi AI/PAT token və ya task token.
- Basic `email:fr_...`.
- Keycloak JWT (Bearer): `/mcp` üçün `aud` claim-ində MCP audience-i (default `<public-base-url>/mcp`),
  `scope` claim-ində isə tələb olunan scope (default `mcp:tools`) olmalıdır. REST JWT üçün API audience-i tələb edir.

Etibarsız və ya olmayan etibarnamə 401 qaytarır:
`WWW-Authenticate: Bearer resource_metadata="<public-base-url>/.well-known/oauth-protected-resource/mcp"`
(rədd edilmiş etibarnamədə əlavə `error="invalid_token"`).

MCP audience-i olan etibarlı JWT-də tələb olunan scope çatışmırsa, server 403 `insufficient_scope` qaytarır:
`WWW-Authenticate: Bearer error="insufficient_scope", scope="mcp:tools", resource_metadata="<public-base-url>/.well-known/oauth-protected-resource/mcp"`.

OAuth kəşfi (RFC 9728): `GET /.well-known/oauth-protected-resource` və `GET /.well-known/oauth-protected-resource/mcp`
eyni sənədi qaytarır (`resource`, `authorization_servers`, `scopes_supported`, `bearer_methods_supported`).

## Limitlər

Ayarlar config faylında `fullrepo.mcp` altındadır, mühit dəyişənləri ilə əvəz olunur:

| Ayar | Mühit dəyişəni | Default |
|---|---|---|
| `audience` | `FULLREPO_MCP_AUDIENCE` | `<public-base-url>/mcp` |
| `required-scope` | `FULLREPO_MCP_REQUIRED_SCOPE` | `mcp:tools` |
| `scopes-supported` | `FULLREPO_MCP_SCOPES_SUPPORTED` (vergüllə) | `mcp:tools` |
| `calls-per-minute` | `FULLREPO_MCP_CALLS_PER_MINUTE` | `120` |
| `call-timeout` | `FULLREPO_MCP_CALL_TIMEOUT` | `30s` |
| `max-request-bytes` | `FULLREPO_MCP_MAX_REQUEST_BYTES` | `1048576` |
| `max-response-bytes` | `FULLREPO_MCP_MAX_RESPONSE_BYTES` | `262144` |

- Dəqiqəlik limit PostgreSQL-də saxlanılır və server instansları arasında paylaşılır (token id, yoxdursa user id üzrə).
  Etibarsız arqumentli çağırışlar da limitə sayılır. Aşıldıqda HTTP 429 və JSON-RPC `-32000` (`rate_limited`).
- Çağırış vaxtı bitərsə alət xətası `timeout` kodu ilə qayıdır. Böyük POST 413 qaytarır.

## Audit

Hər `tools/call` üçün bir `mcp.call` sətri yazılır (hər aktor üçün). Nəticə: `allowed`, `blocked` (qadağa və ya
rate limit) və ya `failed` (timeout daxil). Detallar yalnız `tool`, `ref`, `path`, `id`; fayl məzmunu, patch və
tokenlər heç vaxt yazılmır. Yazma alətlərində əlavə branch adları, `commit_files`-da dəyişiklik sayı və ilk 20 path, `run_batch`-da addım sayı (əmrlər yox) yazılır. O1-dən bəri hər sətirdə `durationMs` (çağırışın serverdəki müddəti) var. `initialize`, `ping`, `tools/list` auditə düşmür.
`/mcp` üçün OAuth JWT çağırışları `actorKind: ai` ilə yazılır. `agent` üçün `azp` dəyərinin kənar boşluqları silinir və dəyər 100 simvola qədər qısaldılır, yararlı `azp` olmadıqda `oauth` yazılır. REST JWT aktoru `human` olaraq qalır.

## AI token yaratmaq

Veb: FullRepo-ya girin, yuxarıdakı "Connect AI" linkinə (`/connect`) keçin, ad (3-100 simvol), istəyə görə agent
və müddət seçin, "Create token" basın. Token yalnız bir dəfə göstərilir; səhifə hazır Claude Code əmrini və JSON
konfiqurasiyanı da verir. Tokeni həmin səhifədən ləğv etmək olar.

API (SSO ilə autentifikasiya olunmuş çağırış lazımdır):

```bash
curl -X POST https://<host>/api/auth/tokens \
  -H "Authorization: Bearer <sso access token>" -H "Content-Type: application/json" \
  -d '{"tokenName":"claude-code","expiresInDays":90,"kind":"ai","agent":"Claude Code"}'
```

Cavabdakı `rawToken` (`fr_...`) bir dəfə qaytarılır.

## Claude Code

```bash
claude mcp add --transport http fullrepo https://<host>/mcp --header "Authorization: Bearer <token>"
```

## Header qəbul edən digər klientlər

```json
{
  "mcpServers": {
    "fullrepo": {
      "type": "http",
      "url": "https://<host>/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

## claude.ai və ChatGPT

claude.ai və ChatGPT custom connector-ları üçün Keycloak 26.8.2-nin `iso` realm-ində OAuth klientləri əvvəlcədən
qeydiyyatdan keçirilməli və PKCE S256 məcburi olmalıdır. Anonim DCR deaktiv qalır. claude.ai üçün redirect URI
`https://claude.ai/api/mcp/auth_callback`, ChatGPT üçün isə onun təqdim etdiyi dəqiq redirect URI qeyd edilməlidir.

Hər iki klientə optional `mcp:tools` scope-u təyin edilir. Scope-un Audience mapper-i access token-ə
`https://fullrepo.iso.com.az/mcp` audience-ini əlavə edir. RFC 8707 üçün `resource-indicators` flag-i deaktiv qalır.
[Keycloak checklist](AI-NATIVE-B-CONTRACT.md#keycloak-checklist)

## Task token-lər

Repozitoriya task token-i (`Settings > Task tokens`) də `Authorization: Bearer fr_...` ilə `/mcp`-yə qoşula bilir.
Belə token yalnız öz repozitoriyasını görür.

## Curl ilə yoxlama

```bash
URL=https://<host>/mcp
H=(-H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -H "MCP-Protocol-Version: 2025-06-18")

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"curl","version":"0"}}}'

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","method":"notifications/initialized"}'   # 202, boş cavab

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"repo":"myrepo","path":"README.md"}}}'
```

Etibarsız və ya yoxdur token 401 və `WWW-Authenticate: Bearer resource_metadata=...` qaytarır.
`initialize`-dan sonra `MCP-Protocol-Version` header-i göndərmək tövsiyə olunur (yoxdursa 2025-03-26 rejimi).

## Cavab formatı dəyişiklikləri

**O (2026-12-03) — kompakt cavablar (default).** Yalnız MCP cavabları; REST cavabları dəyişməyib. Çıxarılan sahələr ya təkrardır,
ya başqa sahədən alınır, ya da parametrlə qaytarılır:

| Alət | Çıxarılan sahə | Haradan alınır |
|---|---|---|
| `list_commits` | hər commit-də `files` (bütün ağacın path → hash xəritəsi), null sahələr (`mergeParent`, kök commit-in `parent`, `authorUid`) | `includeFiles: true`; və ya `get_commit`, `get_tree` |
| `get_tree` | `repoKey`, hər elementdə `url`, qovluqlarda `blobHash: null` | `repo` arqumenti; `url` = `/api/repositories/{repo}/blobs/{blobHash}` |
| `search` | hər nəticədə `commit` | cavabın yuxarısındakı `commit` (eyni dəyər) |
| `get_dependencies`, `find_references`, `get_impact`, `get_changes_since`, `get_code_context` | simvol obyektlərində faylın öz `path`-ı | simvolun aid olduğu obyektin `path`-ı |

Yeni: `get_tree` `offset`/`nextOffset`, `get_commit` `includeFiles` (default `true`, əvvəlki kimi), `compare` `paths`, `read_files`.
Repo daxilindəki client-lər yoxlanıb: web (yalnız qoşulma konfiqurasiyası), VS Code extension və CLI (REST), benchmark skriptləri
(cavabı olduğu kimi modelə ötürür) çıxarılan sahələrdən asılı deyil; AI Hub inteqrasiyası REST + webhook üzərindədir. Ona görə
köhnə formanı qaytaran rejim yoxdur.

## Status

Yoxlanılıb:

- ChatGPT, OAuth ilə prod-da (2026-12-02): oxuma alətləri, `report_finding` və `get_task`.
- Claude Code, Bearer PAT ilə: alətlərin kəşfi və icrası.
- MCP Inspector CLI ilə (lokal): neqativ hallar (səhv token, səhv versiya header-i, yanlış arqumentlər, limitlər).

Yoxlanılmayıb:

- claude.ai: OAuth klienti `fullrepo-mcp-claude` Keycloak-da mövcuddur, lakin axın hələ sınaqdan keçirilməyib.
- Phase H alətləri (`search`, `get_file_outline`, `read_file` sətir aralığı) deploy-dan sonra prod-da yoxlanmalıdır.
