#!/usr/bin/env bash
# Audits the Valkey runtime's two binaries statically (readelf only, nothing
# is run): x86-64 ELF, only the base C libraries, no RPATH or RUNPATH, the
# standard loader, no build or home path inside. Prints each binary's
# libraries and glibc floor.
set -euo pipefail

[[ $# == 2 ]] || { echo 'usage: audit.sh <runtime root> <build folder>' >&2; exit 2; }
root=$1
build=$2
readonly ALLOWED='^(libc|libm|libpthread|librt|libdl)\.so\.[0-9]+$'

status=0
fail() {
  echo "audit: $*" >&2
  status=1
}

for name in valkey-server valkey-cli; do
  binary="$root/bin/$name"
  [[ -f $binary && ! -L $binary ]] || { fail "$name is missing"; continue; }

  header=$(LC_ALL=C readelf -hW "$binary")
  [[ $header == *ELF64* && $header == *'Advanced Micro Devices X86-64'* ]] ||
    fail "$name is not an x86-64 ELF64 binary"
  segments=$(LC_ALL=C readelf -lW "$binary")
  grep -qF '[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]' <<<"$segments" ||
    fail "$name does not use the standard loader"

  dynamic=$(LC_ALL=C readelf -dW "$binary")
  if grep -qE '\((RPATH|RUNPATH)\)' <<<"$dynamic"; then
    fail "$name has an RPATH or RUNPATH"
  fi
  needed=$(awk '/\(NEEDED\)/ { gsub(/[][]/, "", $NF); print $NF }' <<<"$dynamic")
  grep -qxF 'libc.so.6' <<<"$needed" || fail "$name does not link libc.so.6"
  while IFS= read -r lib; do
    [[ -z $lib || $lib =~ $ALLOWED ]] || fail "$name links $lib, which is not in the base set"
  done <<<"$needed"

  floor=$(LC_ALL=C readelf --version-info -W "$binary" |
    grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | sed 's/^GLIBC_//' | sort -uV | tail -n 1)
  [[ -n $floor ]] || fail "$name has no glibc symbol versions"

  if grep -qaF -- "$build" "$binary"; then
    fail "$name contains the build folder $build"
  fi
  if [[ ${#HOME} -gt 1 ]] && grep -qaF -- "$HOME" "$binary"; then
    fail "$name contains the home folder $HOME"
  fi

  echo "audit: $name needs $(tr '\n' ' ' <<<"$needed")(glibc $floor)" >&2
done

exit "$status"
