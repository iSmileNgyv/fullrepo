# Approved FullRepo sandbox images: a toolchain plus the static workspace helper at
# /opt/fullrepo/bin/fullrepo-helper (cli/crates/fullrepo-sandbox-helper). A runner refuses an image
# without it. Build with the cli/ directory as the context, one target per profile:
#
#   docker build -f deploy/sandbox-images/Dockerfile --target python -t fullrepo-sandbox-python:1 cli
#   (targets: python, node, rust, php)
#
# The runner never pulls: build or load the images on the runner's own engine. Workspaces run as
# UID 10001 with HOME=/tmp on a read-only root, so caches go to /tmp and projects keep their
# dependencies inside the workspace (.venv, node_modules, target, vendor are ignored by changes).

FROM rust:1-alpine AS helper
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
# musl: a static binary that runs in any image.
RUN cargo build --locked --release -p fullrepo-sandbox-helper --bin fullrepo-helper \
 && install -D -m 0755 target/release/fullrepo-helper /out/fullrepo-helper \
 && /out/fullrepo-helper version

FROM python:3.12-slim AS python
COPY --from=helper /out/fullrepo-helper /opt/fullrepo/bin/fullrepo-helper
ENV PIP_DISABLE_PIP_VERSION_CHECK=1 PIP_NO_INPUT=1
LABEL fullrepo.helper="fullrepo-helper/1" fullrepo.profile="python"

FROM node:22-slim AS node
COPY --from=helper /out/fullrepo-helper /opt/fullrepo/bin/fullrepo-helper
ENV NPM_CONFIG_UPDATE_NOTIFIER=false NPM_CONFIG_FUND=false NPM_CONFIG_AUDIT=false
LABEL fullrepo.helper="fullrepo-helper/1" fullrepo.profile="node"

FROM rust:1-slim-bookworm AS rust
COPY --from=helper /out/fullrepo-helper /opt/fullrepo/bin/fullrepo-helper
# The registry cache must be writable; the toolchain itself stays read-only.
ENV CARGO_HOME=/tmp/cargo PATH=/usr/local/cargo/bin:$PATH CARGO_NET_RETRY=2
LABEL fullrepo.helper="fullrepo-helper/1" fullrepo.profile="rust"

FROM php:8.3-cli AS php
RUN apt-get update && apt-get install -y --no-install-recommends unzip && rm -rf /var/lib/apt/lists/*
COPY --from=composer:2 /usr/bin/composer /usr/local/bin/composer
COPY --from=helper /out/fullrepo-helper /opt/fullrepo/bin/fullrepo-helper
ENV COMPOSER_HOME=/tmp/composer COMPOSER_NO_INTERACTION=1
LABEL fullrepo.helper="fullrepo-helper/1" fullrepo.profile="php"
