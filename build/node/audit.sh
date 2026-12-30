#!/usr/bin/env bash
# Audits one unpacked Node.js tree statically (readelf and grep only, nothing
# is run): the top-level entries upstream ships and nothing else, exactly the
# known launcher links, bin/node the only ELF file, and bin/node an x86-64
# ELF with the standard loader, no RPATH or RUNPATH, and only glibc, libstdc++
# and libgcc libraries (26 also libatomic). Prints the libraries and the
# glibc floor.
set -euo pipefail

[[ $# == 2 ]] || { echo 'usage: audit.sh <runtime root> <major>' >&2; exit 2; }
root=$1
major=$2
[[ -d $root && ! -L $root ]] || { echo "audit: not a folder: $root" >&2; exit 2; }
readonly ALLOWED='^(libc\.so\.6|libm\.so\.6|libdl\.so\.2|libpthread\.so\.0|librt\.so\.1|libstdc\+\+\.so\.6|libgcc_s\.so\.1|ld-linux-x86-64\.so\.2)$'

status=0
fail() {
  echo "audit: node $major: $*" >&2
  status=1
}

top=$(find "$root" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
[[ $top == $'CHANGELOG.md\nLICENSE\nREADME.md\nbin\ninclude\nlib\nshare' ]] ||
  fail "unexpected top-level entries: $(tr '\n' ' ' <<<"$top")"
special=$(find "$root" ! -type f ! -type d ! -type l -printf '%P\n')
[[ -z $special ]] || fail "special files: $(tr '\n' ' ' <<<"$special")"

# The launcher links, as upstream ships them; 26 has no corepack.
expected='bin/npm -> ../lib/node_modules/npm/bin/npm-cli.js
bin/npx -> ../lib/node_modules/npm/bin/npx-cli.js'
if [[ $major != 26 ]]; then
  expected="bin/corepack -> ../lib/node_modules/corepack/dist/corepack.js
$expected"
fi
links=$(find "$root" -type l -printf '%P -> %l\n' | LC_ALL=C sort)
[[ $links == "$expected" ]] || fail "unexpected links: $(tr '\n' ';' <<<"$links")"
real=$(cd -P "$root" && pwd -P)
while IFS= read -r link; do
  [[ -n $link ]] || continue
  path="$root/${link%% -> *}"
  [[ -f $path ]] || { fail "${link%% -> *} does not point at a file"; continue; }
  resolved=$(cd -P "$(dirname -- "$path")" && cd -P "$(dirname -- "$(readlink "$path")")" && pwd -P)
  [[ $resolved == "$real"/* ]] || fail "${link%% -> *} points outside the tree"
done <<<"$links"

# A superset of the ELF files (the magic at any line start), so a false hit
# fails the audit and never hides a binary.
elf=$(cd "$root" && { LC_ALL=C grep -rlaP '^\x7fELF' . || true; } | sed 's#^\./##' | LC_ALL=C sort)
[[ $elf == bin/node ]] || fail "ELF files other than bin/node: $(tr '\n' ' ' <<<"$elf")"

binary="$root/bin/node"
if [[ ! -f $binary || -L $binary || ! -x $binary ]]; then
  fail 'bin/node is not an executable regular file'
  exit "$status"
fi
header=$(LC_ALL=C readelf -hW "$binary")
[[ $header == *ELF64* && $header == *'Advanced Micro Devices X86-64'* ]] ||
  fail 'bin/node is not an x86-64 ELF64 binary'
[[ $header =~ Type:[[:space:]]+(EXEC|DYN) ]] || fail 'bin/node is not an executable'
segments=$(LC_ALL=C readelf -lW "$binary")
grep -qF '[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]' <<<"$segments" ||
  fail 'bin/node does not use the standard loader'
dynamic=$(LC_ALL=C readelf -dW "$binary")
if grep -qE '\((RPATH|RUNPATH)\)' <<<"$dynamic"; then
  fail 'bin/node has an RPATH or RUNPATH'
fi
needed=$(awk '/\(NEEDED\)/ { gsub(/[][]/, "", $NF); print $NF }' <<<"$dynamic")
grep -qxF 'libc.so.6' <<<"$needed" || fail 'bin/node does not link libc.so.6'
while IFS= read -r lib; do
  # 26 also links GCC's libatomic, which the deb depends on (libatomic1).
  [[ -z $lib || $lib =~ $ALLOWED || ($major == 26 && $lib == libatomic.so.1) ]] ||
    fail "bin/node links $lib, which is not glibc, libstdc++ or libgcc"
done <<<"$needed"
floor=$(LC_ALL=C readelf --version-info -W "$binary" |
  grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | sed 's/^GLIBC_//' | sort -uV | tail -n 1)
[[ -n $floor ]] || fail 'bin/node has no glibc symbol versions'

echo "audit: node $major needs $(tr '\n' ' ' <<<"$needed")(glibc ${floor:-none})" >&2
exit "$status"
