# Shared PostgreSQL setup for the end-to-end runners.
ensure_test_postgres() {
  local container="${FULLREPO_TEST_PG_CONTAINER:-fullrepo-test-pg}"
  if ! docker inspect "$container" >/dev/null 2>&1; then
    docker run -d --name "$container" -p 127.0.0.1:55432:5432 \
      -e POSTGRES_USER=fullrepo_user -e POSTGRES_HOST_AUTH_METHOD=trust \
      --tmpfs /var/lib/postgresql/data postgres:17 >/dev/null
  elif [ "$(docker inspect -f '{{.State.Running}}' "$container")" != true ]; then
    docker start "$container" >/dev/null
  fi

  local admin_url=postgres://fullrepo_user@localhost:55432/postgres
  local ready=0
  for _ in $(seq 1 60); do
    if "$PSQL" "$admin_url" -XAtqc 'SELECT 1' >/dev/null 2>&1; then
      ready=1
      break
    fi
    sleep 1
  done
  [ "$ready" = 1 ] || die "Docker PostgreSQL did not become ready"
  # The session lock lets both runners initialize the same database concurrently.
  "$PSQL" "$admin_url" -Xq -v ON_ERROR_STOP=1 >/dev/null <<'SQL'
SELECT pg_advisory_lock(55432);
SELECT 'CREATE DATABASE fullrepo_rs_test'
WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'fullrepo_rs_test') \gexec
SQL
}

create_test_schema() {
  local schema="$1"
  "$PSQL" "$E2E_DATABASE_URL" -Xq -v ON_ERROR_STOP=1 -v schema="$schema" <<'SQL'
SELECT pg_advisory_lock(55432);
CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;
CREATE SCHEMA :"schema";
SQL
}

drop_test_schema() {
  "$PSQL" "$E2E_DATABASE_URL" -Xq -v ON_ERROR_STOP=1 -v schema="$PG_SCHEMA" <<'SQL'
DROP SCHEMA :"schema" CASCADE;
SQL
}
