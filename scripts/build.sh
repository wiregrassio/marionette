#!/bin/sh
# Build and test Marionette in containers. The host needs only Docker with BuildKit.
#
#   scripts/build.sh <jitter-source-dir> [extra docker build flags...]
#
# Produces marionette:core and marionette:kit, tagged only when every gate has passed. Both
# images copy the test stage's stamp, so a failing format check, lint, or test fails the build. Jitter's source is read through a named
# build context; nothing is written into it. Then it runs the host-level smoke checks against
# the built images, and the documentation citation check.
set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: scripts/build.sh <jitter-source-dir> [extra docker build flags...]" >&2
    exit 64
fi
jitter_src=$1
shift
if [ ! -f "$jitter_src/Cargo.toml" ]; then
    echo "error: $jitter_src is not a Jitter checkout (no Cargo.toml)" >&2
    exit 66
fi

here=$(cd "$(dirname "$0")/.." && pwd)
revision=$(git -C "$here" rev-parse HEAD)
if [ -n "$(git -C "$here" status --porcelain)" ]; then
    revision="$revision-dirty"
fi
jitter_revision=$(git -C "$jitter_src" rev-parse HEAD)

# Build under candidate tags. The names marionette:kit and marionette:core are given only after
# the smoke checks and the documentation checks pass, so a tagged image has passed every gate.
for flavor in kit core; do
    docker build \
        --build-context "jitter=$jitter_src" \
        --build-arg "MARIONETTE_REVISION=$revision" \
        --build-arg "JITTER_REVISION=$jitter_revision" \
        --target "$flavor" \
        --tag "marionette:$flavor-candidate" \
        "$@" \
        "$here"
done

# What only a real container can prove: PID 1 behavior, the launcher, the hang-up rule.
"$here/scripts/smoke.sh" marionette.role=smoke marionette:core-candidate marionette:kit-candidate
"$here/scripts/check-citations.sh"

for flavor in kit core; do
    docker tag "marionette:$flavor-candidate" "marionette:$flavor"
    docker rmi "marionette:$flavor-candidate" >/dev/null
done
docker image ls --format '{{.Repository}}:{{.Tag}} {{.Size}}' marionette
