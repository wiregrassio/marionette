#!/bin/sh
# Format and lint the working tree in a container, exactly as the build gate does.
#
#   scripts/check.sh <jitter-source-dir> [--fix]
#
# With --fix, rustfmt rewrites files instead of only checking them.
set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: scripts/check.sh <jitter-source-dir> [--fix]" >&2
    exit 64
fi
jitter_src=$1
fmt_mode=--check
if [ "${2:-}" = --fix ]; then fmt_mode=''; fi
here=$(cd "$(dirname "$0")/.." && pwd)

docker build --quiet \
    --build-context "jitter=$jitter_src" \
    --target test-env \
    --tag marionette:test-env \
    --label marionette.role=test-env \
    "$here" >/dev/null
docker volume create --label marionette.role=test-cache marionette-test-target >/dev/null
docker volume create --label marionette.role=test-cache marionette-test-registry >/dev/null

# shellcheck disable=SC2086
exec docker run --rm \
    --label marionette.role=test-run \
    --volume "$here:/src" \
    --volume marionette-test-target:/src/target \
    --volume marionette-test-registry:/usr/local/cargo/registry \
    marionette:test-env \
    sh -c "cargo fmt $fmt_mode && cargo clippy --locked --all-targets -- -D warnings"
