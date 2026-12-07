#!/bin/sh
# Host-level checks of the built images: the promises that only hold when Marionette really is
# PID 1 of a real container, which the in-build test stage cannot exercise.
#
#   scripts/smoke.sh <label key=value> <core-image> <kit-image>
#
# Needs Docker and the two images. Every container and volume it
# creates carries the label and is removed on exit. Prints one line per check; exits 1 on the
# first failure.
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: scripts/smoke.sh <label key=value> <core-image> <kit-image>" >&2
    exit 64
fi
label=$1
core=$2
kit=$3
here=$(cd "$(dirname "$0")/.." && pwd)
name="smoke-$$"
container="marionette-$name"

cleanup() {
    docker rm --force "$container" "$container-bare" >/dev/null 2>&1 || true
    docker volume rm "marionette-$name-target" >/dev/null 2>&1 || true
}
trap cleanup EXIT

pass() { echo "ok    $1"; }
fail() {
    echo "FAIL  $1" >&2
    exit 1
}

# One MCP session: requests on stdin, stdin held open for $1 seconds so responses can arrive.
session() {
    hold=$1
    shift
    { printf '%s\n' '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' "$@"
      sleep "$hold"; } | docker exec -i "$container" /bin/marionette mcp 2>/dev/null
}

run_call() {
    printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"run","arguments":{"argv":["sh","-c","%s"],"cwd":".","timeout_s":%s}}}' "$1" "$2" "$3"
}

# 1. The core image is two static binaries and nothing else.
out=$(docker run --rm --label "$label" "$core" version)
[ "${out#marionette }" != "$out" ] || fail "core image: version printed '$out'"
pass "core image runs with no userland ($out)"

# 2. Neither image exposes a port.
for image in "$core" "$kit"; do
    ports=$(docker image inspect --format '{{json .Config.ExposedPorts}}' "$image")
    [ "$ports" = null ] || [ "$ports" = '{}' ] || fail "$image exposes ports: $ports"
done
pass "no image exposes a port"

# 3. Without a mount at /target, init refuses to start and says why.
set +e
out=$(docker run --name "$container-bare" --label "$label" \
    -e MARIONETTE_TARGET=attach -e MARIONETTE_GIT_IDENTITY=none \
    -e MARIONETTE_RUN_TIMEOUT_MAX_S=60 -e MARIONETTE_OUTPUT_MAX_BYTES=65536 \
    -e MARIONETTE_CLONE_TIMEOUT_S=60 -e MARIONETTE_JITTER=off "$kit" 2>&1)
code=$?
set -e
docker rm --force "$container-bare" >/dev/null
[ "$code" -eq 69 ] || fail "no mount: exit $code, wanted 69"
echo "$out" | grep -q 'event=target_not_mounted' || fail "no mount: no target_not_mounted event"
pass "no mount at /target: exit 69, event=target_not_mounted"

# 4. The launcher brings up a clone of this repository on a read-only root filesystem.
"$here/scripts/marionette.sh" up --name "$name" --clone "$here" --image "$kit" \
    --identity "Smoke <smoke@example.invalid>" --jitter off \
    --run-timeout-max 60 --output-max 65536 --clone-timeout 120 -- --label "$label" >/dev/null
[ "$(docker exec "$container" /bin/marionette health)" = ok ] || fail "health after launch"
[ -z "$(docker port "$container")" ] || fail "the launcher published a port"
pass "launcher: clone, healthy, nothing published"

# 5. A process that escapes its process group with setsid is killed by init's sweep.
session 2 "$(run_call 1 'setsid sleep 300 >/dev/null 2>&1 & sleep 0.1' 30)" >/dev/null
if docker exec "$container" sh -c 'grep -l "^sleep$" /proc/[0-9]*/comm' >/dev/null 2>&1; then
    fail "an escaped process survived its call"
fi
docker logs "$container" 2>&1 | grep -q 'event=orphan_killed.*comm=sleep' \
    || fail "no orphan_killed event for the escaped process"
pass "escaped process killed by the orphan sweep"

# 6. Closing stdin kills the call in flight: nothing keeps running for a caller that left.
start=$(date +%s)
session 1 "$(run_call 1 'sleep 300' 60)" >/dev/null
elapsed=$(( $(date +%s) - start ))
# The session must end because stdin closed, not because the run reached its own deadline.
[ "$elapsed" -lt 10 ] || fail "hang-up took $elapsed s: the run was not killed by end of input"
sleep 0.5
if docker exec "$container" sh -c 'grep -l "^sleep$" /proc/[0-9]*/comm' >/dev/null 2>&1; then
    fail "a run outlived its session"
fi
pass "hang-up kills the call in flight"

# 7. A commit made through the tools lands in the volume with the configured identity.
out=$(session 3 \
    '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"write","arguments":{"path":"SMOKE.txt","content":"smoke\n"}}}' \
    "$(run_call 2 'git add SMOKE.txt && git commit -q -m smoke && git log -1 --format=%an:%s' 30)")
echo "$out" | grep -q 'Smoke:smoke' || fail "commit through tools: $out"
pass "write, git add, git commit through the tools"

# 8. `docker stop` ends init promptly with exit 0: PID 1 handles SIGTERM itself.
start=$(date +%s)
docker stop --time 10 "$container" >/dev/null
elapsed=$(( $(date +%s) - start ))
code=$(docker inspect --format '{{.State.ExitCode}}' "$container")
[ "$code" -eq 0 ] || fail "docker stop: exit code $code"
[ "$elapsed" -lt 5 ] || fail "docker stop took $elapsed s"
pass "docker stop: exit 0 in $elapsed s"

echo "smoke: all checks passed"
