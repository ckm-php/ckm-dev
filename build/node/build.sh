#!/usr/bin/env bash
# Repacks the pinned official Node.js Linux x64 tarball of one major as our
# runtime archive: fetch and verify the major's pin, lift the files out of
# the tarball's one top folder (no byte changed), audit the tree statically,
# add the licence and pack it with ck-release. Node is never run here.

node_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$node_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$node_dir/../php/lib/fetch.sh"

if [[ $# -ne 2 || ${2:-} != /* ]]; then
  ck_die "usage: build.sh <major> <absolute empty output directory>"
fi
major=$1
# Checked before the major reaches a path.
case "$major" in
  16 | 18 | 20 | 22 | 24 | 26) ;;
  *) ck_die "not a Node major we build (16, 18, 20, 22, 24, 26): $major" ;;
esac
out=$2
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-node.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$node_dir/lines/$major")
ck_check_release_version 3 "$version" "Node $major"
upstream=$(ck_release_upstream "$version")
[ "${upstream%%.*}" = "$major" ] || ck_die "build/node/lines/$major names Node $upstream, not a $major.x version"
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported Node build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd tar readelf grep

# The lock holds one node pin per major, so select this major's exact pin
# before ck_pin, which wants exactly one line for the name.
# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v node="$upstream" '$1 == "node" && $2 == node' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the node $upstream pin did not load"

line=$(ck_pin node) || exit 1
IFS=$'\t' read -r _ _ url sha size license _ file <<<"$line"
top="node-v$upstream-linux-x64"
[ "$file" = "$top.tar.gz" ] || ck_die "unexpected Node file name: $file"
[ "$url" = "https://nodejs.org/dist/v$upstream/$file" ] || ck_die "unexpected Node URL: $url"
[ "$license" = MIT ] || ck_die "unexpected Node licence in the pin: $license"
archive=$(ck_fetch node "$upstream" "$url" "$sha" "$size" "$file")

# Every member sits under the one expected top folder; ck_unpack then checks
# the paths and links and moves that folder's contents into place as is.
listing=$(tar -tzf "$archive") || ck_die "cannot list $archive"
if awk -F / -v top="$top" '$1 != top { found = 1 } END { exit !found }' <<<"$listing"; then
  ck_die "the Node archive holds something outside $top/"
fi
tree="$work/runtime"
ck_unpack "$archive" "$tree"

bash "$node_dir/audit.sh" "$tree" "$major"

mkdir "$tree/licenses"
install -m 644 "$tree/LICENSE" "$tree/licenses/node.txt"

stem="node-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name node --version "$version" --os "$os" --cpu "$cpu" \
  --license MIT
