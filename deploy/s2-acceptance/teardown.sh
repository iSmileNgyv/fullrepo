#!/usr/bin/env bash
# Removes exactly what setup.sh, build.sh and the tests created for $RID, nothing else.
set -uo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
[[ -f "$ROOT/RID" && "$(cat "$ROOT/RID")" == "$RID" ]] || { echo "not an acceptance directory: $ROOT"; exit 1; }
users=$(cat "$ROOT"/user-* 2>/dev/null)
for side in a b; do
  user=$(cat "$ROOT/user-$side" 2>/dev/null) || continue
  # Sandboxes first, through the user's own engine, then the engine itself.
  runuser -u "$user" -- env -i HOME="$ROOT/home/$side" DOCKER_HOST="$(cat "$ROOT/engine-$side")" \
    sh -c 'docker ps -aq --filter label=fullrepo.runner | xargs -r docker rm -f' 2>&1
  systemctl --user --machine="$user@.host" stop "$RID-engine" 2>&1
  loginctl disable-linger "$user"
  loginctl terminate-user "$user" 2>/dev/null
  for _ in $(seq 1 30); do pgrep -u "$user" >/dev/null || break; sleep 1; done
  pkill -KILL -u "$user" 2>/dev/null
  userdel "$user"
done
docker rm -f "$RID-pg" "$RID-build" 2>/dev/null
rm -rf --one-file-system "$ROOT"
rm -f /root/"$RID"-*.sh
for user in $users; do grep -c "^$user:" /etc/passwd /etc/group /etc/subuid /etc/subgid /var/lib/systemd/linger/* 2>/dev/null; done
ls /run/user
