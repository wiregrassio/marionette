#!/bin/sh
# Run the test suite against the working tree, in a container. The fast loop; the gate is the
# `test` stage that scripts/build.sh runs.
#
#   scripts/test.sh <jitter-source-dir> [cargo test arguments...]
#
# Examples:
#   scripts/test.sh ../jitter                    # everything
#   scripts/test.sh ../jitter --test wire        # one test file
#   scripts/test.sh ../jitter --test wire eof    # tests in it whose name contains "eof"
#
# The container gets tmpfs mounts at /target and /run/marionette, as the gate does, and tests
# run on one thread because they share those two paths.
set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: scripts/test.sh <jitter-source-dir> [cargo test arguments...]" >&2
    exit 64
fi
jitter_src=$1
shift
here=$(cd "$(dirname "$0")/.." && pwd)

docker build --quiet \
    --build-context "jitter=$jitter_src" \
    --target test-env \
    --tag marionette:test-env \
    --label marionette.role=test-env \
    "$here" >/dev/null

docker volume create --label marionette.role=test-cache marionette-test-target >/dev/null
docker volume create --label marionette.role=test-cache marionette-test-registry >/dev/null

exec docker run --rm \
    --label marionette.role=test-run \
    --env MARIONETTE_TEST_FIELD=disposable \
    --tmpfs /target:exec \
    --tmpfs /run/marionette:exec \
    --volume "$here:/src" \
    --volume marionette-test-target:/src/target \
    --volume marionette-test-registry:/usr/local/cargo/registry \
    marionette:test-env \
    cargo test --locked "$@" -- --test-threads=1
