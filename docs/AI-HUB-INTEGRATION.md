# AI Hub integration

How AI Hub runs an AI task against a FullRepo repository without giving the agent more access than the task needs.

The idea: for every task, AI Hub mints a short-lived **task token** that can change only the paths the task needs. Reading
stays unrestricted. This limits the damage of a prompt injection: even a hijacked agent cannot touch anything outside the
listed paths.

## 1. Mint a token per task

The caller needs push on the repository. Authenticate with an SSO session/bearer or a personal access token (PAT).

```http
POST /api/repositories/{repoKey}/task-tokens
Content-Type: application/json

{"name":"aihub-task-123","ttlMinutes":120,"writablePaths":["public_html/src/"],"canMerge":false}
```

Response `201`:

```json
{"id":42,"name":"aihub-task-123","token":"fr_...","email":"owner@example.com","expiresAt":"2026-12-02T12:00:00Z",
 "repoKey":"tabus","writablePaths":["public_html/src/"],"canMerge":false}
```

- `ttlMinutes`: 1..10080 (default 120). `writablePaths`: 1..50 entries; a folder ends with `/`, a file does not, `/` is everything.
  Pass only what the task needs.
- The token belongs to the caller and can only be narrower than the caller. Merge is allowed only if `canMerge` is true
  and the caller can merge. It never manages the repository.
- If the caller is itself a PAT, the new token is a child: it cannot exceed the parent, and revoking or expiring the parent
  revokes the child.
- The raw `token` is returned only in this response. Keep it in memory or a secret store; never log it.
- Errors: `400 invalid_request` (bad paths or ttl), `403 forbidden` (no push, or exceeds the parent).

List with `GET /task-tokens` (own tokens; manage sees all). Expired and revoked tokens are deleted 7 days after expiry.

## 2. Give the token to the agent

CLI (`fr`): set the environment, no login needed.

```sh
export FULLREPO_EMAIL='owner@example.com'   # the "email" from the response
export FULLREPO_TOKEN='fr_...'
fr clone https://fullrepo.example.com tabus
```

`FULLREPO_TOKEN` and `FULLREPO_EMAIL` override stored credentials. `FULLREPO_NO_KEYRING=1` disables the OS keychain.

HTTP API: Basic auth with `email:token`.

```sh
curl -u "$FULLREPO_EMAIL:$FULLREPO_TOKEN" https://fullrepo.example.com/api/repositories/tabus/path-rules/effective
```

## 3. Path enforcement

The server rejects writes outside the token's paths:

```http
HTTP/1.1 403
{"error":"path_forbidden","message":"Read-only paths: infra/a.yml","paths":["infra/a.yml"]}
```

`paths` lists the offending paths (the message shows the first five). Tell the agent to drop those changes.

To let the agent know the rules up front:

- `fr clone`, `fetch` and `pull` write the effective policy to the untracked file `.fullrepo/access.json`:
  `{"default":"read","rules":[{"path":"public_html/src/","access":"write"}]}`. The longest matching path wins.
- `fr access --json` prints that policy; `fr access --json <path>` prints `{"path":"...","access":"read|write"}`.
- Over HTTP: `GET /api/repositories/{repoKey}/path-rules/effective` returns the same shape for the calling credentials.

Suggestion: put the output of `fr access` into the agent prompt, and run `fr access --json <path>` before editing a file.

## 4. Revoke when the task ends

```http
DELETE /api/repositories/{repoKey}/task-tokens/{id}
```

Returns `204`; child tokens are revoked too. Do this on success, failure and cancellation. The expiry is only a safety net.

## 5. Push webhooks

Register a webhook (Settings, Webhooks, or `POST /api/repositories/{repoKey}/webhooks`, manage permission) to learn what the
agent changed.

Events: `push`, `branch.created`, `branch.deleted`, `tag.created`, `release.created`, `pull_request.opened`,
`pull_request.merged`, `pull_request.closed`, `file.added`, `file.modified`, `file.deleted`, `file.moved`.
Optional `branchFilter` (exact name or `release/*`) and `pathFilter` (prefix such as `docs/`).

Request: `POST`, `Content-Type: application/json`, with headers

| Header | Value |
| --- | --- |
| `X-FullRepo-Event` | event name |
| `X-FullRepo-Delivery` | unique delivery id (same as `deliveryId` in the body) |
| `X-FullRepo-Signature` | `sha256=<hex HMAC-SHA256 of the raw body>`, only when the webhook has a secret |

Any 2xx is success. Otherwise the server retries after 1m, 5m, 30m, 2h, 12h (6 attempts), so handlers must be idempotent
(deduplicate on `deliveryId`). Timeout is 10 s, redirects are not followed, and private/loopback targets are refused unless
the server allows them.

`push` payload (also for merges, PR merges and web commits):

```json
{"event":"push","deliveryId":"uuid","repository":{"key":"tabus","name":"Tabus"},"branch":"main",
 "before":"<old head or null>","after":"<new head>",
 "pusher":{"uid":"","email":"","name":""},
 "commits":[{"id":"","message":"","timestamp":"","authorUid":"","authorEmail":"","authorName":""}],
 "files":[{"change":"added|modified|deleted|moved","path":"","oldPath":"(moved only)","blobHash":"(not for deleted)",
           "oldBlobHash":"(modified, deleted, moved)","size":123}]}
```

`commits` are oldest first (at most 100). `files[].oldPath` is set for `moved`. A webhook subscribed only to `file.*` events
receives only those change types.

### Verifying the signature

Compute the HMAC over the **raw request body bytes** (before JSON parsing) and compare in constant time.

TypeScript (Node):

```ts
import { createHmac, timingSafeEqual } from 'node:crypto'

export function verify(rawBody: Buffer, header: string | undefined, secret: string): boolean {
  if (!header) return false
  const expected = 'sha256=' + createHmac('sha256', secret).update(rawBody).digest('hex')
  const a = Buffer.from(expected)
  const b = Buffer.from(header)
  return a.length === b.length && timingSafeEqual(a, b)
}
```

C#:

```csharp
using System.Security.Cryptography;
using System.Text;

static bool Verify(byte[] rawBody, string? header, string secret)
{
    if (header is null) return false;
    using var hmac = new HMACSHA256(Encoding.UTF8.GetBytes(secret));
    var expected = "sha256=" + Convert.ToHexString(hmac.ComputeHash(rawBody)).ToLowerInvariant();
    return CryptographicOperations.FixedTimeEquals(
        Encoding.UTF8.GetBytes(expected), Encoding.UTF8.GetBytes(header));
}
```

In ASP.NET Core, enable request buffering and read the body bytes before model binding so the signature covers the exact bytes sent.

## Summary of the task lifecycle

1. `POST /task-tokens` with the minimal `writablePaths`.
2. Run the agent with `FULLREPO_EMAIL` / `FULLREPO_TOKEN`; show it `fr access --json`.
3. Handle `403 path_forbidden` by dropping the offending changes.
4. Receive the `push` webhook, verify the signature, process `files[]`.
5. `DELETE /task-tokens/{id}`.
