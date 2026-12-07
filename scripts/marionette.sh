#!/bin/sh
# The launcher: start, describe, and stop one Marionette container. It exists so the correct
# launch (no published port, read-only root, the right user, a mounted target) is the easy one.
#
#   scripts/marionette.sh up   --name N (--attach DIR | --clone SOURCE) --image IMAGE \
#                              --identity "Name <email>"|none --jitter FILE|off \
#                              --run-timeout-max S --output-max BYTES --clone-timeout S \
#                              [-- extra docker run flags]
#   scripts/marionette.sh mcp  --name N [--ssh HOST]
#   scripts/marionette.sh down --name N [--forget]
#
# up:   every flag is required; there are no defaults. --attach bind-mounts DIR at /target and
#       runs the container as DIR's owner. --clone clones SOURCE (a URL, or a local repository
#       directory, which is mounted read-only) into the volume marionette-N-target.
# mcp:  prints the MCP server entry a client needs. With --ssh HOST the entry reaches the
#       container on that host over SSH.
# down: removes the container. The clone volume is kept unless --forget is given.
set -eu

die() {
    echo "marionette.sh: $1" >&2
    exit "${2:-64}"
}

owner_of() {
    # GNU stat and BSD stat disagree on flags.
    stat -c '%u:%g' "$1" 2>/dev/null || stat -f '%u:%g' "$1"
}

no_comma() {
    # docker --mount separates its fields with commas and has no escape for one in a path.
    case "$1" in *,*) die "path contains a comma, which docker --mount cannot express: $1" 66 ;; esac
}

need() {
    eval "value=\${$1:-}"
    [ -n "$value" ] || die "missing required flag --$(echo "$1" | tr '_' '-')"
}

command=${1:-}
[ -n "$command" ] || die "usage: marionette.sh up|mcp|down ... (see the header of this file)"
shift

name='' attach='' clone='' image='' identity='' jitter='' run_timeout_max='' output_max=''
clone_timeout='' ssh_host='' forget=no
while [ "$#" -gt 0 ]; do
    case "$1" in
        --name) name=$2; shift 2 ;;
        --attach) attach=$2; shift 2 ;;
        --clone) clone=$2; shift 2 ;;
        --image) image=$2; shift 2 ;;
        --identity) identity=$2; shift 2 ;;
        --jitter) jitter=$2; shift 2 ;;
        --run-timeout-max) run_timeout_max=$2; shift 2 ;;
        --output-max) output_max=$2; shift 2 ;;
        --clone-timeout) clone_timeout=$2; shift 2 ;;
        --ssh) ssh_host=$2; shift 2 ;;
        --forget) forget=yes; shift ;;
        --) shift; break ;;
        *) die "unknown flag $1" ;;
    esac
done

need name
container="marionette-$name"
volume="marionette-$name-target"

case "$command" in
up)
    need image; need identity; need jitter; need run_timeout_max; need output_max
    need clone_timeout
    if [ -n "$attach" ] && [ -n "$clone" ]; then die "give --attach or --clone, not both"; fi
    if [ -z "$attach" ] && [ -z "$clone" ]; then die "give --attach DIR or --clone SOURCE"; fi

    # Everything is appended to "$@" (the extra docker flags), so no path is ever word-split.
    target=''
    if [ -n "$attach" ]; then
        [ -d "$attach" ] || die "--attach $attach is not a directory" 66
        attach=$(cd "$attach" && pwd)
        no_comma "$attach"
        target=attach
        set -- "$@" --mount "type=bind,src=$attach,dst=/target" --user "$(owner_of "$attach")"
    else
        docker volume create --label "marionette=$name" "$volume" >/dev/null
        set -- "$@" --mount "type=volume,src=$volume,dst=/target"
        if [ -d "$clone" ]; then
            clone=$(cd "$clone" && pwd)
            no_comma "$clone"
            set -- "$@" --mount "type=bind,src=$clone,dst=/source,readonly"
            target=clone:/source
        else
            target="clone:$clone"
        fi
    fi
    jitter_env=off
    if [ "$jitter" != off ]; then
        [ -f "$jitter" ] || die "--jitter $jitter is not a file" 66
        jitter=$(cd "$(dirname "$jitter")" && pwd)/$(basename "$jitter")
        no_comma "$jitter"
        set -- "$@" --mount "type=bind,src=$jitter,dst=/etc/marionette/jitter.toml,readonly"
        jitter_env=/etc/marionette/jitter.toml
    fi

    # No --publish, ever: the transport is `docker exec`, and there is no listener to expose.
    docker run --detach \
        --name "$container" \
        --label "marionette=$name" \
        --restart on-failure:5 \
        --read-only \
        --tmpfs /run/marionette:exec,mode=1777 \
        --tmpfs /tmp:exec,mode=1777 \
        --env "MARIONETTE_TARGET=$target" \
        --env "MARIONETTE_GIT_IDENTITY=$identity" \
        --env "MARIONETTE_RUN_TIMEOUT_MAX_S=$run_timeout_max" \
        --env "MARIONETTE_OUTPUT_MAX_BYTES=$output_max" \
        --env "MARIONETTE_CLONE_TIMEOUT_S=$clone_timeout" \
        --env "MARIONETTE_JITTER=$jitter_env" \
        "$@" \
        "$image" >/dev/null

    # Ready means init published the ready file; a container that exits says why in its log.
    tries=0
    until docker exec "$container" /bin/marionette health >/dev/null 2>&1; do
        tries=$((tries + 1))
        state=$(docker inspect --format '{{.State.Status}}' "$container" 2>/dev/null || echo gone)
        if [ "$state" != running ] && [ "$state" != restarting ] || [ "$tries" -gt 600 ]; then
            docker logs --tail 5 "$container" >&2 || true
            die "$container did not become healthy (state: $state)" 69
        fi
        sleep 0.1
    done
    echo "$container is ready"
    ;;
mcp)
    if [ -n "$ssh_host" ]; then
        printf '{"mcpServers":{"%s":{"command":"ssh","args":["%s","docker","exec","-i","%s","/bin/marionette","mcp"]}}}\n' \
            "$container" "$ssh_host" "$container"
    else
        printf '{"mcpServers":{"%s":{"command":"docker","args":["exec","-i","%s","/bin/marionette","mcp"]}}}\n' \
            "$container" "$container"
    fi
    ;;
down)
    docker rm --force "$container" >/dev/null
    if [ "$forget" = yes ]; then
        docker volume rm "$volume" >/dev/null 2>&1 || true
    fi
    echo "$container removed"
    ;;
*)
    die "unknown command $command"
    ;;
esac
