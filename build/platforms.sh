#!/usr/bin/env bash
# The one reader of catalog/platforms.json, the switch that lists the operating
# systems CI gates on and releases are built for (D37), and the one table of
# the OSes and platforms CK Dev knows. Paused systems keep their code and
# build support; they only stop gating and publishing.
#
#   platforms.sh active             the active OS ids, one per line
#   platforms.sh gate-matrix        the active OSes' runner names as one compact
#                                   JSON array, for `fromJSON` in a workflow
#   platforms.sh gate-matrix --all  every known OS's runner, paused ones too,
#                                   in the same shape
#   platforms.sh known              every known OS id, one per line
#   platforms.sh known <name>       every platform (<os>-<cpu>) the runtime is
#                                   built for, paused ones too, one per line
#   platforms.sh runtime <name>     the active platforms (<os>-<cpu>) that the
#                                   runtime is built for, one per line; fails
#                                   when there are none
#
# `known` and `gate-matrix --all` describe what exists, not what is switched
# on, so they never read the switch and work while it is missing or broken.
# Output follows the fixed order linux, macos, windows. A missing, malformed
# or empty switch, an unknown or repeated OS, and an unknown runtime are
# refused with exit 1. Bash 3.2, like the build scripts.

set -euo pipefail

PF_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
PF_FILE="$PF_ROOT/catalog/platforms.json"

# Every known OS and its CI runner, in the fixed order.
PF_TABLE='linux ubuntu-24.04
macos macos-15
windows windows-2025'

pf_die() {
  printf 'platforms: error: %s\n' "$*" >&2
  exit 1
}

# pf_known: every known OS id, one per line.
pf_known() {
  local os runner
  while read -r os runner; do
    printf '%s\n' "$os"
  done <<<"$PF_TABLE"
}

# pf_runners: the runner of each known OS id read from stdin, as one JSON
# array.
pf_runners() {
  local id os runner
  local list=''
  while read -r id; do
    while read -r os runner; do
      if [ "$os" = "$id" ]; then
        list="$list$runner
"
      fi
    done <<<"$PF_TABLE"
  done
  printf '%s' "$list" | jq -cR '[inputs]' -n
}

# pf_active: the validated active OSes, in the fixed order.
pf_active() {
  command -v jq >/dev/null 2>&1 || pf_die "missing command: jq"
  if [ -L "$PF_FILE" ] || [ ! -f "$PF_FILE" ]; then
    pf_die "$PF_FILE is missing or not a regular file"
  fi
  # Slurped, so a file holding two JSON documents is refused too.
  jq -ers --arg known "$(pf_known)" '
    ($known | split("\n")) as $known
    | if length != 1 then error("not one document") else .[0] end
    | if type == "object" and keys == ["active", "schema"] and .schema == 1
         and (.active | type == "array" and length > 0
              and all(.[]; type == "string" and (. as $os | $known | index($os)))
              and (unique | length) == length)
      then .active as $active | $known[] | select(. as $os | $active | index($os))
      else error("invalid") end
  ' "$PF_FILE" 2>/dev/null ||
    pf_die "$PF_FILE must be {\"schema\":1,\"active\":[...]} with one or more of linux, macos, windows, each once"
}

# pf_runtime_platforms <name>: every platform the runtime's build supports.
pf_runtime_platforms() {
  case "$1" in
    php | nginx) echo linux-x86_64 macos-aarch64 ;;
    mysql | valkey | mailpit | composer | phpmyadmin | adminer | node | postgresql) echo linux-x86_64 ;;
    *) pf_die "unknown runtime: $1 (php, nginx, mysql, valkey, mailpit, composer, phpmyadmin, adminer, node or postgresql)" ;;
  esac
}

pf_main() {
  local active os platform supported found
  case "${1:-}" in
    active)
      [ "$#" -eq 1 ] || pf_die "usage: platforms.sh active"
      pf_active
      ;;
    gate-matrix)
      command -v jq >/dev/null 2>&1 || pf_die "missing command: jq"
      if [ "$#" -eq 1 ]; then
        active=$(pf_active)
        pf_runners <<<"$active"
      elif [ "$#" -eq 2 ] && [ "$2" = --all ]; then
        pf_known | pf_runners
      else
        pf_die "usage: platforms.sh gate-matrix [--all]"
      fi
      ;;
    known)
      if [ "$#" -eq 1 ]; then
        pf_known
      elif [ "$#" -eq 2 ]; then
        supported=$(pf_runtime_platforms "$2")
        for platform in $supported; do
          printf '%s\n' "$platform"
        done
      else
        pf_die "usage: platforms.sh known [<name>]"
      fi
      ;;
    runtime)
      [ "$#" -eq 2 ] || pf_die "usage: platforms.sh runtime <name>"
      supported=$(pf_runtime_platforms "$2")
      active=$(pf_active)
      found=0
      for platform in $supported; do
        for os in $active; do
          if [ "${platform%-*}" = "$os" ]; then
            printf '%s\n' "$platform"
            found=1
          fi
        done
      done
      [ "$found" -eq 1 ] || pf_die "$2 has no active platform in $PF_FILE"
      ;;
    *) pf_die "usage: platforms.sh active | gate-matrix [--all] | known [<name>] | runtime <name>" ;;
  esac
}

pf_main "$@"
