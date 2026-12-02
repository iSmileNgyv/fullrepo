# FullRepo — Web UI, path icazələri, webhook-lar (icra planı)

Bu sənəd icraçı agent (Sonnet) üçündür. Hər mərhələ ayrıca götürülür, sonunda qəbul meyarları var.
API referansı: `contract-tests/API.md`. Server: `cli/crates/fullrepo-server`. Format qaydaları: `cli/DESIGN.md`.

## Əsas qərarlar

- **UI üslubu:** GitHub/GitLab kimi — hamının tanıdığı düzülüş. Şəkil/illüstrasiya yoxdur; yalnız ikonlar
  (lucide-react), sıx, oxunaqlı, açıq/qaranlıq tema. GitHub-ın brendi/loqosu kopyalanmır.
- **Stack:** `web/` (repo kökündə) — React + TypeScript + Vite, React Router, TanStack Query, Tailwind,
  `shiki` (syntax highlight), `react-markdown` + `remark-gfm` (README).
- **Paylama:** server `fullrepo.web.dir` konfiqi ilə `web/dist`-i statik verir (tower-http `ServeDir`);
  `/api/*` olmayan bütün yollar `index.html`-ə düşür (SPA fallback). Docker image `web/dist`-i daxil edir.
  Dev rejimində Vite proxy `/api` → server.
- **Auth:** öz login/parol sistemimiz yoxdur — kimlik `auth.iso.com.az` (Keycloak, realm `iso`), icazələr FullRepo-da. Mərhələ 0-a bax.
- **Hər şey UI-dan idarə olunur:** aşağıdakı bütün funksionallıq (üzvlər, path icazələri, webhook-lar,
  branch qaydaları, release/inteqrasiya ayarları) repo **Settings** səhifəsində olmalıdır. CLI-da olub UI-da
  olmayan idarəetmə qalmamalıdır.

## Mərhələ 0 — Kimlik: auth.iso.com.az (ISO SSO)

Prinsip (LifeHub `contracts-shared/access/ACCESS.md` ilə eyni): **Keycloak yalnız «kimdir» deyir; «nə edə bilər» FullRepo-nun
öz bazasındadır.** Keycloak rolları/claim-ləri icazə daşımır. İstifadəçi identifikatoru = Keycloak `sub`.
AI Hub ilə eyni realm `iso`, eyni issuer `https://auth.iso.com.az/realms/iso` — bir dəfə giriş hər iki sistemdə işləyir.

**Sıfırdan başlayırıq:** köhnə istifadəçi/data yoxdur — migrasiya, uyğunluq kodu yazılmır; `migrations/0001_init.sql` birbaşa dəyişdirilə bilər.

### Keycloak tərəfi (realm `iso`, LifeHub `identity/realm` + `configure_login.py`)
- `fullrepo-web`: confidential client, Standard Flow + PKCE S256, redirect `https://<fullrepo-host>/auth/callback`,
  post-logout redirect, backchannel logout URL `https://<fullrepo-host>/auth/backchannel-logout`.
- `fullrepo-cli`: public client, **Device Authorization Grant** (CLI və VS Code üçün).
- Audience mapper `fullrepo-api` hər iki client-in token-inə.
- Client-lər idempotent skriptlə yaradılır (`deploy/keycloak/register-clients.sh`, Keycloak admin API). Əvvəl lokal
  Keycloak-da (`auth.lvh.me:8180`, LifeHub `identity/`) sınanır; production-a tətbiqi sahib təsdiqləyir.

### Server
- Silinir: `/api/auth/register`, `/login`, `/refresh`, parol hash-ləri, `fullrepo_refresh_tokens`, HS256 `jwt.secret`.
- Yeni konfiq: `fullrepo.auth.issuer`, `audience` (`fullrepo-api`), `web_client_id`, `web_client_secret`.
- **Bearer yoxlaması:** JWKS (`<issuer>/protocol/openid-connect/certs`) yaddaşda cache, naməlum `kid` → bir dəfə yenilə;
  RS256, `iss`, `aud ∋ fullrepo-api`, `exp`/`nbf` yoxlanır. Test-lərdə öz test açarı ilə saxta JWKS.
- **Web (BFF):** `/auth/login` → Keycloak-a redirect (state + PKCE), `/auth/callback` → kod mübadiləsi, server tərəfdə sessiya
  (httpOnly, Secure, SameSite=Lax cookie; token-lər brauzerə getmir), access token bitəndə refresh token ilə yenilənir.
  `/auth/logout` → realm RP-initiated logout. `/auth/backchannel-logout` → `sid` üzrə sessiyanı sil.
- **İstifadəçi cədvəli:** `fullrepo_users.user_uid` = Keycloak `sub` (unikal). İlk sorğuda avtomatik yaradılır
  (email, ad token-dən); hər girişdə email/ad yenilənir. `password_hash` sütunu silinir.
- **Hələ heç vaxt girməmiş adamı repo-ya əlavə etmək:** email ilə dəvət (`pending` icazə sətri). Həmin email ilə
  **təsdiqlənmiş** (`email_verified=true`) Keycloak hesabı ilk dəfə girəndə dəvət ona bağlanır.
- **PAT-lər (`fr_`) qalır** — CI, skriptlər, git-mirror üçün. Yalnız SSO ilə daxil olmuş istifadəçi yarada bilər.
- **Platforma admini:** FullRepo-da `fullrepo_users.is_admin` (Keycloak rolu deyil). İlk admin konfiqdən (`fullrepo.auth.bootstrap_admins = ["email"]`).

### CLI / VS Code
- `fr login [server]` → device flow: istifadəçiyə URL + kod göstərilir (brauzeri açır), Keycloak-da təsdiqləyir.
- CLI alınan Keycloak token-i ilə `POST /api/auth/tokens` çağırıb **PAT yaradır** və onu saxlayır (mövcud credential faylı).
  Beləliklə qalan bütün CLI axını dəyişmir, 5 dəqiqəlik token-in yenilənməsi ilə məşğul olmur. `fr logout` PAT-i ləğv edir.

### İcazələr (FullRepo bazasında — dəyişmir, genişlənir)
Owner, repo üzvləri (Read/Write/Maintain/Admin + 10 flag), token override, path qaydaları (Mərhələ D), platforma admini.
ACCESS.md uyğunluğu üçün `GET /api/me/access?resource=repo:<key>` — çağıranın rolları, icazə verilən əməliyyatlar və mənbəyi.

### Sonra (🟢)
Həssas əməliyyatlarda step-up TOTP (repo silmə, owner dəyişmə, üzv/admin idarəsi) — realm-in paylaşılan verifier-i ilə,
ACCESS.md-dəki «Request-bound verification» axını üzrə.

Qəbul: AI Hub-a girmiş brauzer FullRepo-ya parolsuz daxil olur; logout hər ikisindən çıxarır; başqa client-in
(`aihub-web`) token-i FullRepo-da `401` alır (audience); `fr login` device flow ilə işləyir; bütün test-lər saxta JWKS ilə keçir.

## Mərhələ A — UI skeleti və baxış (read-only)

Səhifələr (URL-lər GitHub üslubunda):

| URL | Məzmun |
|---|---|
| `/login` | giriş |
| `/` | repo siyahısı, axtarış, «New repository» |
| `/:repo` | Code tab: branch seçici, fayl ağacı, son commit sətri, README render |
| `/:repo/tree/:ref/*` | qovluq |
| `/:repo/blob/:ref/*` | fayl: highlight, sətir nömrələri, Raw, Blame, History düymələri |
| `/:repo/blame/:ref/*`, `/:repo/commits/:ref/*` | blame, fayl tarixçəsi |
| `/:repo/commits/:ref` | commit siyahısı (gün üzrə qruplaşdırılmış) |
| `/:repo/commit/:id` | commit diff (split/unified seçimi, fayl siyahısı solda) |
| `/:repo/branches`, `/:repo/tags`, `/:repo/releases` | siyahılar |
| `/:repo/compare/:base...:head` | müqayisə |

Repo başlığında tab-lar: **Code · Pull requests · Commits · Branches · Releases · Settings**
(Settings yalnız `can_manage_repo` olanda görünür — `/permissions/effective`-dən).

Qəbul: `npm run build` xətasız; server `web/dist`-i verir; böyük repoda ağac/fayl açılışı sürətlidir;
mobil eni sınmır; açıq/qaranlıq tema.

## Mərhələ B — Yazma əməliyyatları

- Branch yarat/sil, tag yarat/sil, release yarat.
- Pull request: siyahı (Open/Closed/Merged filtri), yaratma (compare səhifəsindən), detal
  (Conversation / Commits / Files changed), merge analizi, merge, close/reopen.
- Web-dən fayl redaktə və yeni fayl (mövcud `POST /commits` — `authoring.rs`).
- İstifadəçi ayarları: `/settings/tokens` — PAT yarat/ləğv et, token-ə repo üzrə override.

## Mərhələ C — Repo Settings (hamısı bir yerdə)

`/:repo/settings` sol menyu ilə:

1. **General** — ad, təsvir, private/public, default branch, repo silmə (təsdiqlə: repo adını yaz).
2. **Members** — istifadəçi əlavə et (email/uid ilə axtarış), rol presetləri:
   `Read` / `Write` / `Maintain` / `Admin` → mövcud 10 boolean-a map olunur; «Advanced» açanda boolean-lar tək-tək.
   Owner silinə/dəyişdirilə bilməz.
3. **Protected paths** — Mərhələ D (hansı fayl/qovluğu kim dəyişə bilməz).
4. **Branches** — protected branch qaydaları (ROADMAP Mərhələ 1; backend hələ yoxdursa bölmə «tezliklə» deyil,
   backend ilə birlikdə gəlir).
5. **Webhooks** — Mərhələ E.
6. **Releases / Integrations** — mövcud `settings` (release_enabled, task_required, semver) və Jira/Generic inteqrasiyaları.

Lazım olan yeni API: `GET /api/users?q=` (üzv əlavə edərkən axtarış; yalnız manage icazəsi olana, max 20 nəticə).

## Mərhələ D — Qorunan fayl/qovluqlar (yazma qadağası)

**Məqsəd:** AI Hub-da bir layihədə işləyən AI task-ı (prompt injection və s. ilə) icazəsi olmayan fayla toxunsa,
o dəyişiklik heç vaxt repo-ya düşməməlidir — nə commit/push, nə merge. **Oxuma məhdudlaşdırılmır** — hər şeyi oxuya bilər.

### Model (mənbə — server bazası)
```sql
CREATE TABLE fullrepo_path_rules (
  id            bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
  repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
  user_id       bigint REFERENCES fullrepo_users(id),        -- null = repo-nun bütün üzvləri
  token_id      bigint REFERENCES fullrepo_user_tokens(id),  -- doluysa yalnız bu token (məs. AI task token-i)
  path          varchar(1024) NOT NULL,   -- 'infra/' (qovluq, `/` ilə bitir), 'config/prod.yml' (fayl), '/' (hamısı)
  access        varchar(8) NOT NULL CHECK (access IN ('read','write')),
  created_at    timestamp NOT NULL
);
```
- `read` = toxunmaq olmaz (əlavə/dəyişmə/silmə/köçürmə); `write` = olar. Ən uzun uyğun path qalib gəlir,
  məs. `/` = read + `src/feature/` = write → «yalnız bu qovluğa yaza bilər».
- Qayda tapılmasa repo səviyyəli icazə (`can_push`) keçərlidir. Path qaydası repo icazəsini **artıra bilməz**.
- Token qaydaları istifadəçi qaydalarının üstünə əlavə məhdudiyyətdir (yalnız daraldır). AI Hub task-a
  dar PAT verir → task istifadəçidən də az şey edə bilər.
- Owner qaydalardan azad deyil, amma qaydaları yalnız owner/`can_manage_repo` dəyişə bilər — UI Settings və API ilə.
- Mərkəzi funksiya: `PathPolicy::load(pool, repo, user, token)` + `check(changed_paths) -> Result<(), Vec<String>>`.

### Server yoxlaması (əsas qoruma)
Push (`sync.rs::push` — hər yeni commit ayrıca, ana commit-ə görə), web commit (`authoring.rs`), PR merge və branch merge
(`pulls.rs`, `branches.rs` — **merge edənin** icazəsi ilə target-dakı dəyişən path-lar): dəyişən/əlavə/silinən **hər path**
üçün `write` lazımdır. Köçürmə = köhnə path silinir + yeni əlavə olunur → hər ikisi yoxlanır.
Rədd → `403 path_forbidden`, `details.paths`-də qadağan path-lar. Bu, hər hansı branch-a push-u da əhatə edir — qadağan
dəyişiklik heç bir branch-a düşmür.

### `.fullrepo/` metadatası (AI-ın bilməsi üçün, qoruma deyil)
- Clone/pull/fetch zamanı CLI server-dən effektiv qaydaları alır (`GET /api/repositories/{key}/path-rules/effective`)
  və `.fullrepo/access.json`-a yazır (izlənmir, commit olunmur). Format: `{"default":"write|read","rules":[{"path":"infra/","access":"read"}]}`.
- Lokal faylı dəyişmək heç nə vermir — server həmişə öz bazasına baxır; növbəti pull faylı yenidən yazır.
- `fr commit` qadağan path-lara toxunan dəyişikliyi **əvvəlcədən** rədd edir, aydın mesajla (AI tez başa düşsün);
  `fr access [path]` — qaydaları/bir path-ın statusunu göstərir (`--json` ilə).
- AI Hub agent təlimatına: «`.fullrepo/access.json`-da `read` olan path-lara toxunma».

### Testlər
Server: icazəsiz push/web commit/merge rədd olunur; köçürmə hər iki path üzrə yoxlanır; token qaydası istifadəçidən dar;
lokal `access.json`-u dəyişib push etmək yenə rədd olunur. CLI: `fr commit` əvvəlcədən rədd, `fr access --json`.

### UI
Settings → **Protected paths**: kimə (hamı / istifadəçi / token) → fayl ağacından path seç → `Read only / Write`.
Cədvəl: path · kimə · access · sil. Fayl səhifəsində kilid ikonu və «Bu faylı dəyişə bilməzsiniz»; redaktə düyməsi deaktiv.

## Mərhələ E — Webhook-lar

Cavab: «fayl bir yerdən başqa yerə gedəndə API çağırmaq» məhz webhook-dur — hadisə olanda server sizin URL-ə POST göndərir.

### Model
```sql
CREATE TABLE fullrepo_webhooks (
  id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
  repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
  url varchar(1000) NOT NULL,
  secret_encrypted text,             -- MasterKey ilə (integrations.rs kimi)
  events text[] NOT NULL,            -- ['push','file.moved',...]
  path_filter varchar(1024),         -- null = hamısı; 'docs/' = yalnız bu prefiks
  branch_filter varchar(255),        -- null = hamısı
  enabled boolean NOT NULL,
  created_at timestamp NOT NULL
);
CREATE TABLE fullrepo_webhook_deliveries (
  id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
  webhook_id bigint NOT NULL REFERENCES fullrepo_webhooks(id) ON DELETE CASCADE,
  event varchar(50) NOT NULL, payload jsonb NOT NULL,
  status varchar(10) NOT NULL,       -- pending / ok / failed
  attempts int NOT NULL, next_attempt_at timestamp, response_code int, response_body varchar(2000),
  created_at timestamp NOT NULL
);
```

### Hadisələr
`push`, `branch.created`, `branch.deleted`, `tag.created`, `release.created`,
`pull_request.opened|merged|closed`, **`file.added`, `file.modified`, `file.deleted`, `file.moved`**.

Fayl hadisələri köhnə və yeni head-in `FileMap`-lərini müqayisə edərək çıxarılır.
`file.moved`: eyni blob hash bir path-dan silinib başqa path-da əlavə olunubsa → `{from, to, hash}`.
Bir push → hər webhook üçün **bir** delivery (fayl hadisələri payload-da massiv kimi), filtrlər tətbiq olunmuş.

### Göndərmə
- Hadisə push transaksiyası ilə eyni tx-də `deliveries`-ə yazılır (itmir); fon worker (gc.rs kimi) götürür.
- Başlıqlar: `X-FullRepo-Event`, `X-FullRepo-Delivery`, `X-FullRepo-Signature: sha256=<HMAC>`.
- Timeout 10 s; retry: 1m, 5m, 30m, 2h, 12h, sonra `failed`.
- Təhlükəsizlik: default olaraq private IP/localhost URL-ləri qadağan (SSRF); konfiqlə açıla bilər
  (`fullrepo.webhooks.allow_private`) — öz şəbəkənizdəki servislər üçün.

### UI
Settings → Webhooks: siyahı, yarat/redaktə (URL, secret, hadisə checkbox-ları, path/branch filtri),
«Test göndər», son delivery-lər (status, cavab kodu, payload/response baxışı, «Yenidən göndər»).

## İcra qaydası

1. Hazırkı commit olunmamış dəyişikliklər əvvəlcə commit olunur.
2. Mərhələ 0 (auth) birinci — UI-ın login-i ona bağlıdır. A-nın baxış səhifələri 0 ilə paralel başlaya bilər.
   A → B → C ardıcıl (UI). D və E backend-ləri A ilə **paralel** gedə bilər (ayrı worktree-lərdə), UI hissələri C-yə qoşulur.
3. Hər mərhələnin sonunda: `cargo test`, `cargo clippy`, `contract-tests/run.sh`, `npm run build`; yeni endpoint-lər `contract-tests/API.md`-yə əlavə olunur; ROADMAP yenilənir.
