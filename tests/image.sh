#!/usr/bin/env bash
# Checks the container image: builds it, unless one is named, and runs it as it is meant to be.
set -euo pipefail

cd "$(dirname "$0")/.."
image=${1:-}
if [ -z "$image" ]; then
  image=logbook:test
  docker build -q -t "$image" . >/dev/null
fi

name=logbook-test-$$
work=$(mktemp -d)
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $1" >&2
  docker logs "$name" >&2 2>&1 || true
  exit 1
}

# Other machines can reach it, so it needs a stationmaster. This one is not there.
key=$(printf '0%.0s' $(seq 64))
echo "stationmaster: { url: 'http://127.0.0.1:1', public_key: '$key' }" >"$work/config.yaml"
chmod 755 "$work"
chmod 644 "$work"/*

start() {
  docker run -d --name "$name" -p 127.0.0.1::8030 -v "$work:/etc/logbook:ro" \
    -v "$name:/var/lib/logbook" --read-only --cap-drop ALL "$image" >/dev/null
  url=http://$(docker port "$name" 8030/tcp | head -1)
  for _ in $(seq 100); do
    curl -sf "$url/readyz" >/dev/null 2>&1 && return
    sleep 0.2
  done
  fail "never became ready"
}

stop() {
  docker stop -t 30 "$name" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
  [ "$code" = 0 ] || fail "exited with $code when stopped"
  docker rm "$name" >/dev/null
}

status() { curl -s -o /dev/null -w '%{http_code}' "$@"; }

user=$(docker inspect -f '{{.Config.User}}' "$image")
case "$user" in "" | 0 | 0:* | root*) fail "runs as root" ;; esac

# Twice, as the second time there is something on the volume.
for _ in 1 2; do
  start
  # Nobody is known without the permissions of a stationmaster.
  [ "$(status "$url/v1/lines")" = 503 ] || fail "answers strangers"
  [ "$(status -d '{}' "$url/v1/logs")" = 503 ] || fail "takes lines from strangers"
  stop
done

size=$(docker image inspect -f '{{.Size}}' "$image")
echo "OK: $image, $((size / 1000000)) MB, user $user"
