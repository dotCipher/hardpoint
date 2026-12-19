#!/usr/bin/env sh
# Wrap Codex (or any CLI coding agent) so Hardpoint tracks its running / done /
# failed state on whichever addressable surface you use.
#
# Usage:
#   codex-wrap.sh codex "fix the failing test"
#   alias codex-hp="$HOME/.config/hardpoint/scripts/codex-wrap.sh codex"

set -eu

if [ "$#" -eq 0 ]; then
    echo "usage: $(basename "$0") <agent-command> [args...]" >&2
    exit 2
fi

bin="${HARDPOINT_BIN:-$HOME/.local/bin/hardpoint}"
if [ ! -x "$bin" ]; then
    bin="$(command -v hardpoint || true)"
fi

source_name="${HARDPOINT_SOURCE:-codex}"
session="${HARDPOINT_SESSION:-${source_name}-$$}"
dir="$(pwd)"
title="$*"

emit() {
    if [ -n "$bin" ]; then
        "$bin" emit \
            --source "$source_name" \
            --session "$session" \
            --state "$1" \
            --title "$title" \
            --directory "$dir" >/dev/null 2>&1 || true
    fi
}

cleanup() {
    code=$?
    if [ "$code" -eq 0 ]; then
        emit done
    else
        emit failed
    fi
    exit "$code"
}
trap cleanup EXIT INT TERM

emit running
"$@"
