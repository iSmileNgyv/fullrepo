#!/usr/bin/env bash
# Builds the four approved sandbox images on this machine's engine (DOCKER_HOST): run from anywhere.
#   deploy/sandbox-images/build.sh [TAG]      default tag 1
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
tag="${1:-1}"
for profile in python node rust php; do
  docker build -f "$root/deploy/sandbox-images/Dockerfile" --target "$profile" \
    --label "fullrepo.sandbox=$tag" -t "fullrepo-sandbox-$profile:$tag" "$root/cli"
done
docker image ls --filter "label=fullrepo.sandbox=$tag" --format '{{.Repository}}:{{.Tag}} {{.Size}}'
