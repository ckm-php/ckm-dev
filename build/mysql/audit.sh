#!/usr/bin/env bash
# Audits MySQL's dynamic dependencies: Ubuntu 24.04's base set, bundled libraries, nothing missing.

set -euo pipefail

[[ $# == 2 ]] || { echo 'usage: audit.sh <mysqld executable> <runtime root>' >&2; exit 2; }
binary=$1
root=$(realpath -m "$2")

# The base set plus libnuma.
readonly ALLOWED='^(libc|libm|libpthread|librt|libdl|libstdc\+\+|libgcc_s|libnuma)\.so\.[0-9.]+$'

status=0
# shellcheck disable=SC2034 # the ldd arrow column, kept for readability
while read -r name arrow path; do
  case "$name" in
    linux-vdso.so.1 | /lib64/ld-linux-x86-64.so.2) ;;
    *)
      path=$(realpath -m "$path")
      if [[ $name =~ $ALLOWED ]]; then
        [[ $path == /usr/lib/x86_64-linux-gnu/* ]] || {
          echo "audit: $name resolves outside the system folder: $path" >&2
          status=1
        }
      else
        case "$path" in
          "$root"/lib/* | "$root"/lib/private/*) ;;
          *)
            echo "audit: $name is neither an allowed system library nor bundled: $path" >&2
            status=1
            ;;
        esac
      fi
      ;;
  esac
done < <(ldd "$binary")

if ldd "$binary" | grep -q 'not found'; then
  echo 'audit: mysqld has unresolved dependencies' >&2
  status=1
fi

exit "$status"
