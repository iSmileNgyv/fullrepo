# FullRepo MCP

## /mcp nədir

`/mcp` FullRepo serverinin daxilindəki MCP (Model Context Protocol) endpoint-idir. Transport: stateless
Streamable HTTP (`POST /mcp`, hər sorğuya JSON cavab, sessiya və SSE yoxdur; `GET`/`DELETE` 405 qaytarır).

- Bütün alətlər yalnız oxuyur (read-only), heç nəyi dəyişmir.
- İcazələr REST API ilə eynidir: alət köhnə HTTP handler-lərdən keçir, token görə bilmədiyini MCP də göstərmir.
- Hər `tools/call` auditə yazılır (`mcp.call`) və repozitoriyanın "AI activity" səhifəsində görünür.
  Faylın məzmunu və patch-lər auditə düşmür.

## Alətlər

| Alət | Nə edir |
|---|---|
| `list_repositories` | Əlçatan repozitoriyaların siyahısı. |
| `get_tree` | Ref və path üzrə qovluq ağacı. |
| `read_file` | Faylın mətni (256 KiB-a qədər, binar fayl üçün yalnız ölçü). |
| `list_commits` | Branch üzrə commit tarixçəsi (`limit` 1-100). |
| `get_commit` | Bir commit; `patch: true` ilə diff də. |
| `compare` | İki ref arasında fərq (`base`, `head`). |
| `list_branches` | Branch-lar. |
| `list_pulls` | Pull request-lər (`status`: open, closed, merged). |
| `get_pull` | Bir pull request-in təfərrüatı. |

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

claude.ai və ChatGPT custom connector-ları OAuth tələb edir və öz header-ləri göndərməyə imkan vermir. OAuth
hələ dəstəklənmir; bu növbəti addımdır.

## Task token-lər

Repozitoriya task token-i (`Settings > Task tokens`) də `Authorization: Bearer fr_...` ilə `/mcp`-yə qoşula bilir.
Belə token yalnız öz repozitoriyasını görür.

## Curl ilə yoxlama

```bash
URL=https://<host>/mcp
H=(-H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream")

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"curl","version":"0"}}}'

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'

curl -s "$URL" "${H[@]}" -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"repo":"myrepo","path":"README.md"}}}'
```

Etibarsız və ya yoxdur token 401 və `WWW-Authenticate: Bearer` qaytarır.
