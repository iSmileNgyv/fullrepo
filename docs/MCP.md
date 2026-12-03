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

| Alət | Nə edir |
|---|---|
| `list_repositories` | Əlçatan repozitoriyaların siyahısı. |
| `get_tree` | Ref və path üzrə qovluq ağacı. |
| `read_file` | Faylın mətni (256 KiB-a qədər, binar fayl üçün yalnız ölçü). `structuredContent`: `{path, ref, commit, size, truncated, binary, content}`; binar faylda `binary: true`, `content: null`. |
| `list_commits` | Branch üzrə commit tarixçəsi (`limit` 1-100). |
| `get_commit` | Bir commit; `ref` branch, tag və ya commit ID ola bilər (`id` köhnə alias); `patch: true` ilə diff də. |
| `compare` | İki ref arasında fərq (`base`, `head`). |
| `list_branches` | Branch-lar. |
| `list_pulls` | Pull request-lər (`status`: open, closed, merged; `limit` 1-100, `offset`). |
| `get_pull` | Bir pull request-in təfərrüatı. |
| `get_repo_stats` | UTC tarix aralığı üzrə repozitoriya statistikası (`from` və `to` opsionaldır). Hesabatın şərhini yazmazdan əvvəl çağırın. |
| `write_report` | `from`, `to`, opsional `title` və Markdown `commentary` ilə hesabatı saxlayır. `push` icazəsi tələb olunur. Server statistikanı özü hesablayıb hesabata əlavə edir. |

### Səhifələmə və kəsilmə

- `list_commits`: `limit` (1-100, default 30) və `fromCommit`; nəticədəki `nextCursor` növbəti çağırışda `fromCommit` kimi verilir (null = son səhifə).
- `list_pulls`: `limit` (1-100, default 30) və `offset`; nəticədə `totalCount` və `nextOffset` (null = son səhifə).
- `get_tree`: ən çox 1000 element, kəsilibsə `truncated` bildirilir.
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
tokenlər heç vaxt yazılmır. `initialize`, `ping`, `tools/list` auditə düşmür.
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

## Status

Yoxlanılıb (lokal):

- MCP Inspector CLI ilə: 9 alətin hamısı və neqativ hallar (səhv token, səhv versiya header-i, yanlış arqumentlər, limitlər).
- Claude Code, Bearer PAT ilə: alətlərin kəşfi və icrası.

Yoxlanılmayıb:

- claude.ai və ChatGPT ilə tam OAuth axını. Yoxlama Keycloak konfiqurasiyası və ictimai deployment mərhələsində aparılacaq.
