#!/bin/sh
# The demo: a contained `claude -p` agent whose ONLY tools are a running Marionette's MCP tools
# makes a change to a clone of this repository inside a volume and commits it there.
#
#   scripts/demo.sh <task-file> <label key=value> <model>
#
# What it does:
#   1. Launches marionette:kit with a clone of this repo's HEAD in a fresh volume.
#   2. Runs `claude -p` from an empty directory with every built-in tool removed
#      (--tools ""), no MCP server but this one (--strict-mcp-config), and an allow list of
#      exactly Marionette's nine tools. The agent has no other way to touch anything.
#   3. Checks, from outside the agent's reach, that the volume now holds new commits by the
#      demo identity and a clean work tree, and exports them as a patch.
#
# Outputs land in .demo/<timestamp>/: task.md, mcp.json, transcript.jsonl,
# stderr.log, base, head, demo.patch, summary.txt. The container and volume are removed.
# Applying the patch and running the gate on it is the coordinator's step, not this script's:
# the agent's own report is never the evidence.
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: scripts/demo.sh <task-file> <label key=value> <model>" >&2
    exit 64
fi
task_file=$1
label=$2
model=$3
[ -f "$task_file" ] || { echo "no such task file: $task_file" >&2; exit 66; }

here=$(cd "$(dirname "$0")/.." && pwd)
name=demo
container="marionette-$name"
server="marionette"
identity_name="Marionette Demo Agent"
identity_email="demo-agent@marionette.invalid"
run="$here/.demo/$(date '+%Y-%m-%d-%H%M%S')"
mkdir -p "$run"
cp "$task_file" "$run/task.md"

cleanup() {
    "$here/scripts/marionette.sh" down --name "$name" --forget >/dev/null 2>&1 || true
    rm -rf "$empty"
}
# The agent runs from an empty directory outside any repository, so nothing reaches it but
# the MCP server. TMPDIR chooses where.
empty=$(mktemp -d "${TMPDIR:-/tmp}/marionette-demo.XXXXXX")
trap cleanup EXIT

"$here/scripts/marionette.sh" up --name "$name" --clone "$here" --image marionette:kit \
    --identity "$identity_name <$identity_email>" --jitter off \
    --run-timeout-max 300 --output-max 65536 --clone-timeout 120 -- --label "$label"

in_target() { docker exec "$container" git -C /target "$@"; }
base=$(in_target rev-parse HEAD)
echo "$base" > "$run/base"

printf '{"mcpServers":{"%s":{"command":"docker","args":["exec","-i","%s","/bin/marionette","mcp"]}}}\n' \
    "$server" "$container" > "$run/mcp.json"

allowed=''
for tool in inspect list read find search write edit run vitals; do
    allowed="$allowed mcp__${server}__${tool}"
done

echo "agent starting: model $model, tools:$allowed"
set +e
# shellcheck disable=SC2086
( cd "$empty" && claude -p "$(cat "$run/task.md")" \
    --model "$model" \
    --mcp-config "$run/mcp.json" --strict-mcp-config \
    --tools "" \
    --allowedTools $allowed \
    --output-format stream-json --verbose \
    > "$run/transcript.jsonl" 2> "$run/stderr.log" )
agent_exit=$?
set -e

head=$(in_target rev-parse HEAD)
echo "$head" > "$run/head"
commits=$(in_target rev-list --count "$base..$head")
dirty=$(in_target status --porcelain | wc -l | tr -d ' ')
authors=$(in_target log --format='%an <%ae>' "$base..$head" | sort -u)
in_target format-patch --stdout "$base..$head" > "$run/demo.patch"
calls=$(grep -o '"type":"tool_use"' "$run/transcript.jsonl" | wc -l | tr -d ' ')
foreign=$(grep -o '"type":"tool_use"[^}]*"name":"[^"]*"' "$run/transcript.jsonl" \
    | grep -o '"name":"[^"]*"' | grep -v "\"name\":\"mcp__${server}__" | sort -u | tr '\n' ' ')

{
    echo "agent exit: $agent_exit"
    echo "model: $model"
    echo "base: $base"
    echo "head: $head"
    echo "new commits: $commits"
    echo "uncommitted paths left: $dirty"
    echo "commit authors: $authors"
    echo "tool calls in transcript: $calls"
    echo "tool calls outside marionette: ${foreign:-none}"
    echo "files changed:"
    in_target diff --stat "$base..$head"
} | tee "$run/summary.txt"

status=0
[ "$agent_exit" -eq 0 ] || { echo "FAIL: agent exited $agent_exit" >&2; status=1; }
[ "$commits" -ge 1 ] || { echo "FAIL: no new commit in the volume" >&2; status=1; }
[ "$dirty" -eq 0 ] || { echo "FAIL: uncommitted changes left in the volume" >&2; status=1; }
[ "$authors" = "$identity_name <$identity_email>" ] \
    || { echo "FAIL: commit author is not the demo identity" >&2; status=1; }
[ -z "$foreign" ] || { echo "FAIL: the agent used a tool that is not Marionette's" >&2; status=1; }
echo "outputs: $run"
exit $status
