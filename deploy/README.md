# Deploying the FullRepo server

Build the image from the platform root for the target host's architecture. Add `--platform linux/amd64` if building on an ARM machine for an x86-64 host.

```sh
docker build -f deploy/Dockerfile.server -t fullrepo:latest cli/
```

To move the image to another host without a registry:

```sh
docker save fullrepo:latest | gzip > fullrepo.tar.gz
docker load -i fullrepo.tar.gz      # on the destination host
```

The root `docker-compose.yml` is a working example (server + PostgreSQL). The server listens on port 8081 and applies its database migrations on startup.

| Variable | Value |
|---|---|
| `FULLREPO_DB_URL` | `postgres://postgres:5432/fullrepo_db` (a `jdbc:postgresql://` URL is also accepted). A native URL can carry its own credentials. |
| `FULLREPO_DB_USERNAME` | PostgreSQL username. Overrides the username in `FULLREPO_DB_URL` when set. |
| `FULLREPO_DB_PASSWORD` | PostgreSQL password. Overrides the password in `FULLREPO_DB_URL` when set. |
| `FULLREPO_BLOB_PATH` | Blob storage directory, `/app/data/blobs` by default. Mount a volume there. |
| `FULLREPO_JWT_SECRET` | Signing key, standard Base64 with at least 32 decoded bytes (`openssl rand -base64 48`). |

`FULLREPO_DATABASE_URL` takes precedence over the variables above.

The image runs as UID/GID 10001. A new named volume inherits the image directory's ownership. When mounting an existing volume, give UID 10001 read and write access first:

```sh
docker run --rm --user 0 --entrypoint chown \
  -v FULLREPO_BLOB_VOLUME:/app/data/blobs \
  fullrepo:latest -R 10001:10001 /app/data/blobs
```

The image health check calls `GET /healthz`. A successful response means startup, including the database migrations, finished.

Install the CLI (both executables, `fullrepo` and `fr`) from the platform root:

```sh
cargo install --locked --path cli/crates/fullrepo-cli
```
