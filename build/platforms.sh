#!/usr/bin/env bash
# The one reader of catalog/platforms.json (D37) and the one table of OSes and platforms.
#
#   platforms.sh active                   active OS ids
#   platforms.sh gate-matrix              their runner names as a JSON array
#   platforms.sh gate-matrix --with <os>  the same plus that known OS
#   platforms.sh known [<name>]           every OS id, or every platform of a runtime
#   platforms.sh runtime <name>           the runtime's active platforms; fails if none
#
# `known` never reads the switch. A bad switch or unknown name exits 1. Bash 3.2.

set -euo pipefail

PF_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
PF_FILE="$PF_ROOT/catalog/platforms.json"

PF_TABLE='linux ubuntu-24.04
macos macos-15
windows windows-2025'

pf_die() {
  printf 'platforms: error: %s\n' "$*" >&2
  exit 1
}

pf_known() {
  local os runner
  while read -r os runner; do
    printf '%s\n' "$os"
  done <<<"$PF_TABLE"
}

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

pf_active() {
  command -v jq >/dev/null 2>&1 || pf_die "missing command: jq"
  if [ -L "$PF_FILE" ] || [ ! -f "$PF_FILE" ]; then
    pf_die "$PF_FILE is missing or not a regular file"
  fi
  # Slurped, so two JSON documents are refused.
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
      elif [ "$#" -eq 3 ] && [ "$2" = --with ]; then
        found=0
        for os in $(pf_known); do
          [ "$os" != "$3" ] || found=1
        done
        [ "$found" -eq 1 ] || pf_die "unknown OS: $3"
        active=$(pf_active)
        for os in $(pf_known); do
          for platform in $active "$3"; do
            if [ "$os" = "$platform" ]; then
              printf '%s\n' "$os"
              break
            fi
          done
        done | pf_runners
      else
        pf_die "usage: platforms.sh gate-matrix [--with <os>]"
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
    *) pf_die "usage: platforms.sh active | gate-matrix [--with <os>] | known [<name>] | runtime <name>" ;;
  esac
}

pf_main "$@"
