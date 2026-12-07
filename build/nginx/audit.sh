#!/usr/bin/env bash
# Check the runtime's target and prevent undeclared dynamic dependencies.
set -euo pipefail

[[ $# == 3 ]] || { echo 'usage: audit.sh <nginx executable> <os> <cpu>' >&2; exit 2; }
binary=$1
case "$2/$3" in
  linux/x86_64)
    header=$(LC_ALL=C readelf -hW "$binary")
    [[ $header == *ELF64* && $header == *'Advanced Micro Devices X86-64'* ]]
    # `libssl` and `libcrypto` are the system OpenSSL the SSL module links
    # (round 23); the deb's Depends and the catalog README carry them. The
    # t64-renamed sonames on newer hosts resolve to the same libraries.
    LC_ALL=C readelf -dW "$binary" | awk '
      /RPATH|RUNPATH/ { bad = 1 }
      /NEEDED/ && $0 !~ /\[(libc|libm|libpthread|librt|libdl|libssl|libcrypto)\.so\.[0-9a-zA-Z]+\]/ { bad = 1 }
      /NEEDED/ && $0 ~ /\[libc\.so\.6\]/ { libc = 1 }
      END { exit bad || !libc }
    '
    LC_ALL=C readelf --version-info -W "$binary" | awk '
      { for (i = 1; i <= NF; i++) if ($i ~ /^GLIBC_/) {
          n = split(substr($i, 7), parts, ".")
          seen = 1
          if (n < 2 || parts[1] != 2 || parts[2] > 39 || (parts[2] == 39 && parts[3] > 0)) bad = 1
      } }
      END { exit bad || !seen }
    '
    ;;
  macos/aarch64)
    [[ $(lipo -archs "$binary") == arm64 ]]
    otool -L "$binary" | awk 'NR > 1 && $1 !~ /^\/(usr\/lib|System\/Library)\// { bad = 1 } END { exit bad || NR < 2 }'
    otool -l "$binary" | awk '
      $1 == "cmd" && $2 == "LC_RPATH" { bad = 1 }
      $1 == "minos" { n++; if ($2 != "12.0") bad = 1 }
      END { exit bad || n != 1 }
    '
    ;;
  *) echo "unsupported audit target: $2/$3" >&2; exit 1 ;;
esac
