#!/usr/bin/env bash
# End-to-end test against a real Docker daemon: no line may be lost or repeated
# across container start, restart, stop/start, crash and down/up.
# Usage: tests/e2e-docker.sh [path-to-logwhale]   (IMAGE=alpine by default)
set -u
BIN=$(realpath "${1:-target/debug/logwhale}")
IMAGE=${IMAGE:-alpine}
WORK=$(mktemp -d)
FAILS=0
cd "$WORK" || exit 1

cat > compose.yml <<YML
name: lwtest
services:
  web:
    image: $IMAGE
    network_mode: none
    init: true
    command: ["/bin/sh","-c","r=\$\$(date +%s); i=0; while true; do i=\$\$((i+1)); echo out-\$\$r-\$\$i; echo err-\$\$r-\$\$i >&2; sleep 0.3; done"]
  burst:
    image: $IMAGE
    network_mode: none
    init: true
    command: ["/bin/sh","-c","r=\$\$(date +%s); i=0; while [ \$\$i -lt 3000 ]; do i=\$\$((i+1)); echo burst-\$\$r-\$\$i; done; sleep 600"]
  crash:
    image: $IMAGE
    network_mode: none
    profiles: [crash]
    command: ["/bin/sh","-c","echo about-to-crash; exit 3"]
YML

cleanup() {
  [ -n "${PID:-}" ] && kill "$PID" 2>/dev/null
  docker compose --profile crash down -t 1 >/dev/null 2>&1
  rm -rf "$WORK"
}
trap cleanup EXIT

check() { # description, command...
  local what=$1; shift
  if "$@" >/dev/null 2>&1; then echo "PASS  $what"; else echo "FAIL  $what"; FAILS=$((FAILS+1)); fi
}
dc() { docker compose "$@" >/dev/null 2>&1; }
# Append the engine's own copy of every line to the expectation.
snapshot() { for s in web burst; do docker compose logs --no-log-prefix --no-color "$s" 2>/dev/null >> truth.txt; done; }
count() { grep -c -- "$1" out.json; }

docker compose --profile crash down -t 1 >/dev/null 2>&1
"$BIN" --json logs -f </dev/null >out.json 2>status.txt &
PID=$!
sleep 3
check "waits when nothing is running (does not exit)" kill -0 "$PID"
check "reports that it is waiting" grep -q 'waiting for containers' status.txt

dc up -d; sleep 5
check "picks up containers started later" test "$(count '"message":"out-')" -gt 3
check "receives stderr too" test "$(count '"message":"err-')" -gt 3

dc restart -t 1; sleep 5
check "announces a restart" grep -q 'container restarted' out.json
before=$(count '"message":"out-'); sleep 3
check "keeps streaming after restart" test "$(count '"message":"out-')" -gt "$before"

dc stop -t 1; sleep 3
check "announces the exit" grep -q 'exited with code' out.json
check "stays alive while everything is stopped" kill -0 "$PID"
dc start; sleep 4
before=$(count '"message":"out-'); sleep 3
check "resumes after stop/start" test "$(count '"message":"out-')" -gt "$before"

dc stop -t 1; sleep 3; snapshot
dc down -t 1; sleep 3
check "announces removal" grep -q 'container removed' out.json
dc up -d; sleep 5
before=$(count '"message":"out-'); sleep 3
check "attaches to re-created containers" test "$(count '"message":"out-')" -gt "$before"

dc --profile crash up -d crash; sleep 4
check "shows output of a container that dies immediately" grep -q about-to-crash out.json
check "reports its exit code" grep -q 'exited with code 3' out.json

dc stop -t 1; sleep 4; snapshot
grep -E '^(out|err|burst)-' truth.txt | sort > want.txt
grep -oE '"message":"(out|err|burst)-[0-9]+-[0-9]+"' out.json | cut -d'"' -f4 | sort > got.txt
echo "      engine has $(wc -l < want.txt) lines, logwhale delivered $(wc -l < got.txt)"
check "no line lost or duplicated" cmp want.txt got.txt

kill -TERM "$PID"; sleep 2
check "exits on SIGTERM" bash -c "! kill -0 $PID"
check "leaves no docker process behind" bash -c "! pgrep -f 'docker logs --[f]ollow'"
PID=

# --- plain `docker logs -f NAME`
dc up -d web; sleep 2
"$BIN" --json docker logs -f lwtest-web-1 </dev/null >out.json 2>status.txt &
PID=$!
sleep 3; dc restart -t 1 web; sleep 3
before=$(count '"message":"out-'); sleep 2
check "docker logs -f survives a restart" test "$(count '"message":"out-')" -gt "$before"
kill "$PID"; PID=

# --- --tail and mistakes
"$BIN" --json logs -f --tail 2 web </dev/null >out.json 2>/dev/null &
PID=$!; sleep 1.5; kill "$PID"; PID=
check "--tail limits the backlog" test "$(count '"message"')" -lt 20
timeout 20 "$BIN" --plain logs -f nosuchservice </dev/null >err.txt 2>&1
check "unknown service is an error, not an endless wait" bash -c 'grep -qi "no such service" err.txt'

echo; echo "failures: $FAILS"
[ "$FAILS" -eq 0 ] || { echo '--- status'; tail -5 status.txt; }
exit "$FAILS"
