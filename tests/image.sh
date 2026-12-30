#!/usr/bin/env bash
# Checks the container image: builds it, unless one is named, and reads a store with it.
set -euo pipefail

cd "$(dirname "$0")/.."
image=${1:-}
if [ -z "$image" ]; then
  image=logbook:test
  docker build -q -t "$image" . >/dev/null
fi

fail() {
  echo "FAIL: $1" >&2
  exit 1
}

user=$(docker inspect -f '{{.Config.User}}' "$image")
case "$user" in "" | 0 | 0:* | root*) fail "runs as root" ;; esac

# An empty volume, which it has to be able to read. Nothing is served yet.
said=$(docker run --rm --read-only --cap-drop ALL "$image" read /var/lib/logbook shop)
[ -z "$said" ] || fail "finds lines in an empty store: $said"

size=$(docker image inspect -f '{{.Size}}' "$image")
echo "OK: $image, $((size / 1000000)) MB, user $user"
