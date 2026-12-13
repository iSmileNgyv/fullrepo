# Deploying the FullRepo server

Build the image from the platform root for the target host's architecture. Add `--platform linux/amd64` if building on an ARM machine for an x86-64 host.

```sh
docker build -f deploy/Dockerfile.server -t fullrepo:latest .
```

To move the image to another host without a registry:

```sh
docker save fullrepo:latest | gzip > fullrepo.tar.gz
docker load -i fullrepo.tar.gz      # on the destination host
```

The root `docker-compose.yml` is a working example (server + PostgreSQL). The server listens on port 8081 and applies its database migrations on startup.

| Variable | Value |
|---|---|
| `FULLREPO_DATABASE_URL` | `postgres://host:5432/fullrepo_db` (may include `user:password@`). |
| `FULLREPO_DB_USERNAME` | PostgreSQL username; overrides the one in the URL. |
| `FULLREPO_DB_PASSWORD` | PostgreSQL password; overrides the one in the URL. |
| `FULLREPO_BLOB_PATH` | Blob storage directory, `/app/data/blobs` by default. Mount a volume there. |
| `FULLREPO_SECURITY_MASTER_KEY` | Base64 of 32 bytes (`openssl rand -base64 32`). Encrypts the Keycloak refresh tokens kept in web sessions (and integration secrets). If empty a random key is used per process: sessions and integration secrets do not survive a restart. |
| `FULLREPO_PORT` | Listen port, 8081 by default. |
| `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY` | Repository key whose published releases are downloadable without sign-in (`/api/downloads`, `/install.sh`). Empty: downloads off. See [docs/RELEASES.md](../docs/RELEASES.md). |
| `FULLREPO_RELEASES_MINIMUM_CLIENT` | Oldest CLI/agent version this server accepts, advertised at `/api/version` (default `0.1.0`). |
| `FULLREPO_RELEASES_MAX_ASSET_BYTES` | Largest release asset accepted (default 512 MiB). Assets are stored under `<blob path>/.releases/`. |

The image serves the Rust API. Build and run the [Next.js web component](../web/README.md#build-and-deploy-the-web-component) separately. Route both components through the same public origin, using the edge routing example in the web guide. The Rust server's optional `FULLREPO_WEB_DIR` supports older static bundles if supplied separately.

## Identity (Keycloak SSO)

FullRepo has no accounts or passwords of its own. People sign in with the shared realm `iso` at `https://auth.iso.com.az`
(the same realm as AI Hub); FullRepo only reads *who* they are from the token and keeps every permission in its own
database. The first admins come from `bootstrap-admins` (matched against the **verified** email of the token).

| Variable (config key `fullrepo.auth.*`) | Value |
|---|---|
| `FULLREPO_AUTH_ISSUER` (`issuer`) | `https://auth.iso.com.az/realms/iso`. Endpoints are derived as `<issuer>/protocol/openid-connect/...`. |
| `FULLREPO_AUTH_INTERNAL_ISSUER` (`internal-issuer`) | Optional base for the server's own calls (JWKS, token endpoint) when the public issuer is not reachable from the container. |
| `FULLREPO_AUTH_AUDIENCE` (`audience`) | Required `aud` of bearer tokens, `fullrepo-api`. |
| `FULLREPO_AUTH_WEB_CLIENT_ID` / `FULLREPO_AUTH_WEB_CLIENT_SECRET` | The confidential client `fullrepo-web` used by the browser login. |
| `FULLREPO_AUTH_CLI_CLIENT_ID` | Public client `fullrepo-cli` advertised to `fr login` (device flow). |
| `FULLREPO_PUBLIC_BASE_URL` (`public-base-url`) | Externally visible URL of this server, e.g. `https://fullrepo.example.org` (redirect URIs, post-logout redirect, trusted `Origin`). |
| `FULLREPO_AUTH_COOKIE_SECURE` (`cookie-secure`) | `true` (default). Set `false` only for plain-http local development. |
| `FULLREPO_AUTH_BOOTSTRAP_ADMINS` (`bootstrap-admins`) | Comma-separated emails that become platform admins on their first verified login. |

### Smart Search (optional tuning)

| Variable | Default / meaning |
|---|---|
| `FULLREPO_SEARCH_ENABLED` | `true`. Background indexer for code search. |
| `FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_ENTRIES` | `16`. Commit snapshots kept in memory (LRU). `0` disables the cache. |
| `FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_BYTES` | `134217728` (128 MiB). Estimated bytes for cached + in-use snapshots; larger snapshots are served but not cached. `0` disables the cache. |
| `FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_CONCURRENT_BUILDS` | `4`. Parallel snapshot builds; more wait. |

The byte limit covers the snapshot cache and snapshots held by active requests, not the whole process. Platform admins
can read the cache metrics at `GET /api/admin/search/snapshot-cache`.

### Repository map and dependency graph (optional tuning)

| Variable | Default / meaning |
|---|---|
| `FULLREPO_GRAPH_ENABLED` | `true`. Background worker that builds the dependency graph of every default-branch tip (after the search indexer). Other refs are built on the first request. |
| `FULLREPO_GRAPH_INTERVAL_MS` | `2000`. Pause between worker passes. |
| `FULLREPO_GRAPH_MAX_STORED_PER_REPO` | `8`. Stored graphs per repository: the default-branch tip plus the most recently used. |
| `FULLREPO_GRAPH_REQUEST_BUILD_TIMEOUT_MS` | `3000`. How long a request waits for a build; then it answers `status: building` and the build continues. |
| `FULLREPO_GRAPH_MAX_BUILD_MS` | `120000` (`fullrepo.graph.max-build-ms`). A build running longer is aborted, nothing is stored, one warning is logged, and that commit is not built again for 1 min, doubling up to 1 h (in memory). Meanwhile the API answers `status: failed`, `reason: timeout`. |
| `FULLREPO_GRAPH_MAX_IMPACT_DEPTH` | `5`. Upper bound of the `depth` parameter of impact queries. |
| `FULLREPO_GRAPH_CACHE_MAX_ENTRIES` | `8`. Loaded graphs kept in memory (LRU). `0` disables the cache. |
| `FULLREPO_GRAPH_CACHE_MAX_BYTES` | `67108864` (64 MiB). Estimated bytes of cached and in-use graphs; larger graphs are served but not cached. |

Background loops (graph worker, search indexer) back off after consecutive database errors: the pause doubles from
their interval up to 60 s, with one warning per step, and resets after a success.

| Variable | Default / meaning |
|---|---|
| `FULLREPO_SHUTDOWN_TIMEOUT_MS` | `10000` (`fullrepo.shutdown-timeout-ms`). On SIGTERM/SIGINT the server stops accepting requests and cancels graph builds and indexer batches; the process exits after this time even if a task does not stop. |

Graphs and per-blob analysis facts are stored in PostgreSQL (`fullrepo_graph_snapshots`, `fullrepo_graph_facts`),
per repository, compressed; facts are deleted with their blobs by GC. Platform admins can read the cache metrics at
`GET /api/admin/graph/cache`. Config keys live under `fullrepo.graph` (`cache.max-entries`, `cache.max-bytes`).

Config-file keys accept kebab-case (`web-client-id`) and snake_case (`web_client_id`). Terminate TLS in front of the server
and forward `X-Forwarded-For`; the browser cookie is `HttpOnly; SameSite=Lax; Secure`.

### Registering the Keycloak clients

`deploy/keycloak/register-clients.sh` creates (or updates, it is idempotent) `fullrepo-web` (confidential, code flow +
PKCE S256, back-channel logout) and `fullrepo-cli` (public, device grant), both with an audience mapper that adds
`fullrepo-api` to their access tokens. Try it on the local identity stack first (default target
`http://auth.lvh.me:8180`, realm `iso`); applying it to production is the owner's decision.

```sh
export KC_ADMIN_USER=admin KC_ADMIN_PASSWORD=...        # never passed as arguments
deploy/keycloak/register-clients.sh --web-url http://localhost:8081 --dry-run   # preview, contacts nothing
deploy/keycloak/register-clients.sh --web-url http://localhost:8081 --print-secret
# production, after approval:
deploy/keycloak/register-clients.sh --keycloak-url https://auth.iso.com.az --web-url https://fullrepo.example.org
```

Copy the printed secret to `FULLREPO_AUTH_WEB_CLIENT_SECRET`. A browser already signed in at AI Hub enters FullRepo without a
password; logging out of either ends the shared session, and Keycloak notifies `POST /auth/backchannel-logout`.
Bearer tokens issued for other clients (e.g. `aihub-web`) are rejected because they lack the `fullrepo-api` audience.

Personal access tokens (`fr_...`, HTTP Basic) remain for CI and scripts, but only a signed-in user can create one: through
`fr login` (device flow, which mints one for that machine) or the web UI.

The image runs as UID/GID 10001. A new named volume inherits the image directory's ownership. When mounting an existing volume, give UID 10001 read and write access first:

```sh
docker run --rm --user 0 --entrypoint chown \
  -v FULLREPO_BLOB_VOLUME:/app/data/blobs \
  fullrepo:latest -R 10001:10001 /app/data/blobs
```

### Backup and restore

A backup is the database **and** the blob volume: file contents live only in `FULLREPO_BLOB_PATH`, so a database dump
alone restores history, permissions and indexes but no file content. Both can be taken while the server runs, database
first:

```sh
pg_dump -Fc "$DATABASE_URL" > fullrepo-$(date +%F).dump
docker run --rm -v FULLREPO_BLOB_VOLUME:/blobs:ro -v "$PWD":/out alpine \
  tar czf /out/fullrepo-blobs-$(date +%F).tar.gz -C /blobs .
```

Blobs are content-addressed and written before the commit that references them, so a blob copy taken after the dump
contains every blob the dump references. GC only removes blobs unreferenced for longer than `FULLREPO_GC_GRACE_PERIOD`
(24h), so take the copy within that window. Restore both into an empty database and volume (`pg_restore -d …`, unpack the
archive, `chown -R 10001:10001`) and start the server; migrations and indexes are already in the dump. The integration test
`tests/backup.rs` performs this cycle against a running server and compares commits, tree, search, graph and blob
content before and after.

The image health check calls `GET /healthz`. A successful response means startup, including the database migrations, finished.

Install the CLI (both executables, `fullrepo` and `fr`) from the platform root:

```sh
cargo install --locked --path cli/crates/fullrepo-cli
```
