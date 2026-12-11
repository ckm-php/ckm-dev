#!/usr/bin/env bash
# The one reader of catalog/platforms.json, the switch that lists the operating
# systems CI gates on and releases are built for (D37). Paused systems keep
# their code and build support; they only stop gating and publishing.
#
#   platforms.sh active          the active OS ids, one per line
#   platforms.sh gate-matrix     the active OSes' runner names as one compact
#                                JSON array, for `fromJSON` in a workflow
#   platforms.sh runtime <name>  the active platforms (<os>-<cpu>) that the
#                                runtime is built for, one per line; fails
#                                when there are none
#
# Output follows the fixed order linux, macos, windows. A missing, malformed
# or empty switch, an unknown or repeated OS, and an unknown runtime are
# refused with exit 1. Bash 3.2, like the build scripts.

set -euo pipefail

PF_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
PF_FILE="$PF_ROOT/catalog/platforms.json"

pf_die() {
  printf 'platforms: error: %s\n' "$*" >&2
  exit 1
}

# pf_active: the validated active OSes, in the fixed order.
pf_active() {
  command -v jq >/dev/null 2>&1 || pf_die "missing command: jq"
  if [ -L "$PF_FILE" ] || [ ! -f "$PF_FILE" ]; then
    pf_die "$PF_FILE is missing or not a regular file"
  fi
  # Slurped, so a file holding two JSON documents is refused too.
  jq -ers '
    ["linux", "macos", "windows"] as $known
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
    mysql) echo linux-x86_64 ;;
    *) pf_die "unknown runtime: $1 (php, nginx or mysql)" ;;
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
      [ "$#" -eq 1 ] || pf_die "usage: platforms.sh gate-matrix"
      active=$(pf_active)
      jq -cR '[inputs] | map({linux: "ubuntu-24.04", macos: "macos-15", windows: "windows-2025"}[.])' \
        -n <<<"$active"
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
    *) pf_die "usage: platforms.sh active | gate-matrix | runtime <name>" ;;
  esac
}

pf_main "$@"
