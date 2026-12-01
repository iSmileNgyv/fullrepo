#!/usr/bin/env bash
# psql inside the Docker test container (no Homebrew postgres)
args=()
for arg in "$@"; do
  arg="${arg//localhost:55432/localhost:5432}"
  args+=("${arg//127.0.0.1:55432/127.0.0.1:5432}")
done
exec docker exec -i fullrepo-test-pg psql "${args[@]}"
