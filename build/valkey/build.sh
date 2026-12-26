#!/usr/bin/env bash
# Builds the Valkey runtime archive from the pinned GitHub tag archive:
# fetch and verify the pin, check the commit the archive was made from,
# build the server and the client with the bundled jemalloc and Lua (no TLS,
# no systemd), strip them, audit both, and pack the tree with ck-release.

valkey_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$valkey_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$valkey_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-valkey.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$valkey_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid Valkey version"
upstream=${version%-ck*}
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported Valkey build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd git gzip tar make cc strip readelf awk

# The tag archive is only as good as the tag; the commit it was cut from is
# pinned here too (valkey-io/valkey tag 9.2.2).
readonly VALKEY_COMMIT=c949477343c6fcdd984530d905f8b73f35951da8

# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v valkey="$upstream" '$1 == "valkey" && $2 == valkey' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the valkey $upstream pin did not load"

line=$(ck_pin valkey) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
archive=$(ck_fetch valkey "$upstream" "$url" "$sha" "$size" "$file")
commit=$(git get-tar-commit-id < <(gzip -dc -- "$archive")) ||
  ck_die "the Valkey archive carries no commit id"
[ "$commit" = "$VALKEY_COMMIT" ] ||
  ck_die "the Valkey archive was made from commit $commit, expected $VALKEY_COMMIT"

src="$work/src"
ck_unpack "$archive" "$src"
jobs=$(ck_jobs)
# A cleared environment, so no CFLAGS, PREFIX, MALLOC or BUILD_LUA from the
# caller reaches make. BUILD_LUA stays unset: its default links Lua into the
# server, which EVAL needs. SOURCE_DATE_EPOCH keeps the host name out of the
# build id (src/mkreleasehdr.sh); the source tree's own time is used.
epoch=$(stat -c %Y "$src")
env -i PATH=/usr/bin:/bin HOME="$work" LC_ALL=C TZ=UTC \
  SOURCE_DATE_EPOCH="$epoch" GIT_CEILING_DIRECTORIES="$work" \
  make -C "$src" -j "$jobs" BUILD_TLS=no USE_SYSTEMD=no MALLOC=jemalloc

# Lua is in the server only if its module archive was linked in.
LC_ALL=C readelf -sW "$src/src/valkey-server" | awk '$8 == "lua_pcall" { found = 1 } END { exit !found }' ||
  ck_die "valkey-server was built without Lua"

tree="$work/runtime"
mkdir -p "$tree/bin" "$tree/licenses/spdx"
for bin in valkey-server valkey-cli; do
  strip -o "$tree/bin/$bin" "$src/src/$bin"
  chmod 755 "$tree/bin/$bin"
done

# Licences: Valkey's own, every bundled library linked into the two
# binaries, and the SPDX texts the tree refers to.
install -m 644 "$src/COPYING" "$tree/licenses/valkey.txt"
install -m 644 "$src/deps/jemalloc/COPYING" "$tree/licenses/jemalloc.txt"
install -m 644 "$src/deps/lua/COPYRIGHT" "$tree/licenses/lua.txt"
install -m 644 "$src/deps/libvalkey/COPYING" "$tree/licenses/libvalkey.txt"
install -m 644 "$src/deps/hdr_histogram/LICENSE.txt" "$tree/licenses/hdr_histogram.txt"
install -m 644 "$src/deps/hdr_histogram/COPYING.txt" "$tree/licenses/hdr_histogram-cc0.txt"
install -m 644 "$src/deps/fpconv/LICENSE.txt" "$tree/licenses/fpconv.txt"
install -m 644 "$src/deps/lz4/LICENSE" "$tree/licenses/lz4.txt"
for text in "$src"/LICENSES/*.txt; do
  install -m 644 "$text" "$tree/licenses/spdx/$(basename -- "$text")"
done
# linenoise and fast_float carry their licence only in a source header.
awk '{ print } index($0, "POSSIBILITY OF SUCH DAMAGE") { found = 1; exit } END { exit !found }' \
  "$src/deps/linenoise/linenoise.c" >"$tree/licenses/linenoise.txt" ||
  ck_die "the linenoise licence header was not found"
awk '/^\/\// { print; next } { exit }' "$src/deps/fast_float/ffc.h" >"$tree/licenses/fast_float.txt"
grep -q 'MIT License' "$tree/licenses/fast_float.txt" || ck_die "the fast_float licence header was not found"
chmod 644 "$tree/licenses/linenoise.txt" "$tree/licenses/fast_float.txt"

bash "$valkey_dir/audit.sh" "$tree" "$work"

stem="valkey-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name valkey --version "$version" --os "$os" --cpu "$cpu" \
  --license 'BSD-3-Clause AND BSD-2-Clause AND MIT AND BSL-1.0 AND (CC0-1.0 OR BSD-2-Clause) AND (Apache-2.0 OR MIT OR BSL-1.0)'
