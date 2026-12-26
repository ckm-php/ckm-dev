#!/usr/bin/env bash
# Audits the Mailpit binary statically (readelf only, nothing is run): an
# x86-64 ELF64 executable with no program interpreter and no dynamic
# section, so it needs nothing from the host.
set -euo pipefail

[[ $# == 1 ]] || { echo 'usage: audit.sh <mailpit executable>' >&2; exit 2; }
binary=$1
[[ -f $binary && ! -L $binary ]] || { echo "audit: not a regular file: $binary" >&2; exit 1; }

status=0
header=$(LC_ALL=C readelf -hW "$binary")
[[ $header == *ELF64* && $header == *'Advanced Micro Devices X86-64'* ]] || {
  echo 'audit: mailpit is not an x86-64 ELF64 binary' >&2
  status=1
}
[[ $header =~ Type:[[:space:]]+EXEC ]] || {
  echo 'audit: mailpit is not a plain executable' >&2
  status=1
}
segments=$(LC_ALL=C readelf -lW "$binary")
if grep -qE '^[[:space:]]+(INTERP|DYNAMIC)[[:space:]]' <<<"$segments"; then
  echo 'audit: mailpit is dynamically linked' >&2
  status=1
fi
exit "$status"
