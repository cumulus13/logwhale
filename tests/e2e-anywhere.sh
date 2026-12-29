#!/usr/bin/env bash
# `logwhale -f NAME` must work outside the project directory (real Docker).
# Usage: tests/e2e-anywhere.sh [path-to-logwhale]   (IMAGE=alpine by default)
set -u
BIN=$(realpath "${1:-target/debug/logwhale}")
IMAGE=${IMAGE:-alpine}
WORK=$(mktemp -d)
FAILS=0
mkdir -p "$WORK/anyproj" "$WORK/elsewhere"
cat > "$WORK/anyproj/compose.yml" <<YML
services:
  api:
    image: $IMAGE
    network_mode: none
    init: true
    command: ["/bin/sh","-c","while true; do echo api-alive; sleep 0.5; done"]
YML
up() { (cd "$WORK/anyproj" && docker compose up -d >/dev/null 2>&1); }
down() { (cd "$WORK/anyproj" && docker compose down -t 1 >/dev/null 2>&1); }
trap 'down; rm -rf "$WORK"' EXIT
check() {
  local what=$1; shift
  if "$@" >/dev/null 2>&1; then echo "PASS  $what"; else echo "FAIL  $what"; FAILS=$((FAILS+1)); sed 's/^/      /' "$WORK/out" | tail -5; fi
}
# run SECONDS args...: run logwhale from an unrelated directory
run() { local t=$1; shift; (cd "$WORK/elsewhere" && timeout "$t" "$BIN" --plain "$@" </dev/null >"$WORK/out" 2>&1); return 0; }
has() { grep -q -- "$1" "$WORK/out"; }

down
(cd "$WORK/elsewhere" && exec "$BIN" --plain -f anyproj </dev/null >"$WORK/out" 2>&1) &
PID=$!
sleep 3
check "waits for a project that is not up yet" kill -0 "$PID"
up; sleep 5
check "streams it once it starts" has api-alive
down; sleep 3; up; sleep 5
check "stays attached across down/up" test "$(grep -c 'container detected' "$WORK/out")" -ge 1
kill "$PID"; wait "$PID" 2>/dev/null
run 4 -f anyproj;            check "project name" has api-alive
run 4 -f api;                check "service name" has api-alive
run 4 -f anyproj-api-1;      check "container name" has api-alive
run 4 -f;                    check "no name, single project" has api-alive
run 20 anyproj;              check "without -f" has api-alive
run 20 logs --tail 1 api;    check "explicit logs word" has api-alive
run 20 nosuchname;           check "unknown name lists what exists" has 'projects: anyproj'
echo; echo "failures: $FAILS"
exit "$FAILS"
