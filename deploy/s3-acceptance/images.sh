#!/usr/bin/env bash
# S3 acceptance: the approved sandbox images, built inside OS user A's rootless engine (its pulls and
# build cache disappear with that user at teardown; the host's engine is not used) and copied into
# user B's engine. Run after s2-acceptance/setup.sh and after the source is in /var/tmp/$RID/src.
#   RID=... ./images.sh
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
[[ -f "$ROOT/RID" && "$(cat "$ROOT/RID")" == "$RID" ]] || { echo "not an acceptance directory: $ROOT"; exit 1; }
as() { # side command... : as that OS user, with only its own engine
  local side="$1"; shift
  runuser -u "$(cat "$ROOT/user-$side")" -- env -i HOME="$ROOT/home/$side" PATH=/usr/bin:/bin \
    DOCKER_HOST="$(cat "$ROOT/engine-$side")" "$@"
}
started=$(date +%s)
as a bash "$ROOT/src/deploy/sandbox-images/build.sh" 1
for profile in python node rust php; do
  as a docker save "fullrepo-sandbox-$profile:1" | as b docker load -q
done
for side in a b; do
  echo "engine $side:"; as "$side" docker image ls --filter label=fullrepo.sandbox=1 --format '  {{.Repository}}:{{.Tag}} {{.ID}} {{.Size}}'
  for profile in python node rust php; do
    printf '  %s helper: %s\n' "$profile" \
      "$(as "$side" docker run --rm --network=none --read-only --user=10001:10001 "fullrepo-sandbox-$profile:1" /opt/fullrepo/bin/fullrepo-helper version)"
  done
done
echo "images built and loaded in $(( $(date +%s) - started )) s"
