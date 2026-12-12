#!/usr/bin/env bash
# S2 acceptance: isolated test environment on a shared Linux host (docs/AI-CODING-S2-REPORT.md).
# Creates ONLY resources named after $RID: two system users with their own rootless Docker engines
# (user systemd services), a work directory, a PostgreSQL test container. Touches nothing else.
#   RID=frs2-YYYYMMDD-xxxx ./setup.sh
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
MIN_FREE_GB=15
free_gb=$(df -BG --output=avail / | tail -1 | tr -dc 0-9)
if (( free_gb < MIN_FREE_GB )); then echo "only ${free_gb} GB free, need ${MIN_FREE_GB}"; exit 1; fi
[[ -e "$ROOT" ]] && { echo "$ROOT exists"; exit 1; }

install -d -m 0711 "$ROOT" "$ROOT/home" "$ROOT/bin"
echo "$RID" > "$ROOT/RID"

# The upstream dockerd-rootless.sh in short: rootlesskit gives dockerd its own user, mount and network
# namespaces; inside, dockerd starts with the rootless defaults (data in ~/.local/share/docker,
# socket in $XDG_RUNTIME_DIR/docker.sock).
cat > "$ROOT/bin/dockerd-rootless.sh" <<'SH'
#!/bin/sh
set -e
if [ "$_DOCKERD_ROOTLESS_CHILD" = 1 ]; then
  rm -f /run/docker /run/containerd /run/xtables.lock
  exec dockerd --exec-opt native.cgroupdriver=systemd "$@"
fi
export _DOCKERD_ROOTLESS_CHILD=1
exec rootlesskit --net=slirp4netns --mtu=65520 --slirp4netns-sandbox=auto --slirp4netns-seccomp=auto \
  --disable-host-loopback --port-driver=builtin --copy-up=/etc --copy-up=/run --propagation=rslave \
  --state-dir="$XDG_RUNTIME_DIR/dockerd-rootlesskit" "$0" "$@"
SH
chmod 0755 "$ROOT/bin/dockerd-rootless.sh"

sub=1000000000
for side in a b; do
  user="${RID//-/}$side"; user="${user:0:31}"
  useradd --system --create-home --home-dir "$ROOT/home/$side" --shell /usr/sbin/nologin "$user"
  usermod --add-subuids "$sub-$((sub+65535))" --add-subgids "$sub-$((sub+65535))" "$user"
  sub=$((sub+65536))
  uid=$(id -u "$user")
  echo "$user" > "$ROOT/user-$side"
  loginctl enable-linger "$user"
  for _ in $(seq 1 50); do [[ -d /run/user/$uid ]] && break; sleep 0.2; done
  # The engine as a service of the user's own systemd: memory, CPU and PIDs are delegated to it.
  systemd-run --user --machine="$user@.host" --unit="$RID-engine" --property=Delegate=yes \
      --setenv=HOME="$ROOT/home/$side" --setenv=XDG_RUNTIME_DIR="/run/user/$uid" \
      --setenv=PATH=/usr/bin:/usr/sbin:/bin:/sbin \
      "$ROOT/bin/dockerd-rootless.sh"
  for _ in $(seq 1 100); do [[ -S /run/user/$uid/docker.sock ]] && break; sleep 0.3; done
  echo "unix:///run/user/$uid/docker.sock" > "$ROOT/engine-$side"
done

# The sandbox image, copied from the host engine: the test engines pull nothing.
for side in a b; do
  user=$(cat "$ROOT/user-$side"); uid=$(id -u "$user")
  docker save python:3.12-slim | runuser -u "$user" -- env DOCKER_HOST="unix:///run/user/$uid/docker.sock" docker load -q
done

# PostgreSQL for the tests on port 55432 (PGPORT: the server and the tools of `docker exec`), in memory and bounded, in a network namespace of its own with only a
# loopback interface (--network none). run-tests.sh runs every test inside that namespace: a test
# can reach PostgreSQL and the processes of its own run, nothing on the host or beyond.
docker run -d --name "$RID-pg" --label "fullrepo.s2-acceptance=$RID" \
  --memory=1g --cpus=2 --pids-limit=512 --network=none \
  --tmpfs /var/lib/postgresql/data:rw,size=2g \
  -e POSTGRES_USER=fullrepo_user -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=fullrepo_rs_test \
  -e PGPORT=55432 \
  postgres:17-alpine -c max_connections=300 -c listen_addresses=localhost >/dev/null
for _ in $(seq 1 60); do docker exec "$RID-pg" pg_isready -U fullrepo_user -p 55432 -q && break; sleep 1; done
echo "ready: $ROOT"
