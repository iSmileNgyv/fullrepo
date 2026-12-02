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
| `FULLREPO_JWT_SECRET` | Signing key, standard Base64 with at least 32 decoded bytes (`openssl rand -base64 48`). |
| `FULLREPO_PORT` | Listen port, 8081 by default. |

`FULLREPO_WEB_DIR` (set to `/app/web` in the image) is the directory with the built web UI; unset it to serve the API only.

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
