#!/bin/sh
# Every `src/<file>.rs::<Symbol>` citation in the docs must name a file that exists and a
# symbol that file defines. Docs cite enforcement by symbol; this keeps the citations true.
#
#   scripts/check-citations.sh
set -eu

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"
status=0
count=0

# Whether file $1 defines symbol $2: as an item, an enum variant or field, or a macro call.
defines() {
    grep -q -E "(fn|struct|enum|const|static|type|mod|trait)[ ]+$2\\b|^ *(pub )?$2[,:( {]|^ *$2\$|\\b$2!" "$1"
}

docs="CLAUDE.md README.md CONTRIBUTING.md docs/*.md"

check() { # $1 citation as written, $2 file, $3 symbols separated by spaces
    count=$((count + 1))
    if [ ! -f "$2" ]; then
        echo "no such file: $1"
        status=1
        return
    fi
    for symbol in $3; do
        if ! defines "$2" "$symbol"; then
            echo "no such symbol: $1 ($symbol is not defined in $2)"
            status=1
        fi
    done
}

# src/<file>.rs::A::b : the file exists and defines A and b.
# shellcheck disable=SC2086
for citation in $(grep -h -o -E '(src|tests)/[A-Za-z0-9_/]+\.rs::[A-Za-z0-9_:!]+' $docs | sort -u); do
    check "$citation" "${citation%%::*}" "$(echo "${citation#*::}" | sed 's/::/ /g; s/!//g')"
done

# tools/<file>.rs::<Symbol> is relative to src/.
# shellcheck disable=SC2086
for citation in $(grep -h -o -E '(^|[^/a-z])tools/[a-z_]+\.rs::[A-Za-z0-9_]+' $docs \
        | grep -o -E 'tools/.*' | sort -u); do
    check "$citation" "src/${citation%%::*}" "${citation#*::}"
done

# `module::Symbol` in backticks names src/<module>.rs.
# shellcheck disable=SC2086
for citation in $(grep -h -o -E '`(config|target|init|session|registry|proc|glob|log|sys|health)::[A-Za-z0-9_:]+`' $docs \
        | tr -d '`' | sort -u); do
    check "$citation" "src/${citation%%::*}.rs" "$(echo "${citation#*::}" | sed 's/::/ /g')"
done

echo "citations checked: $count"
exit $status
