#!/usr/bin/env bash
# Repacks the pinned upstream Mailpit release as our runtime archive: fetch
# and verify the pin, accept only the three files upstream ships, audit that
# the binary is a static x86-64 executable, and pack the tree with
# ck-release. No Mailpit bytes are rebuilt.

mailpit_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$mailpit_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$mailpit_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-mailpit.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$mailpit_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid Mailpit version"
upstream=${version%-ck*}
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported Mailpit build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd tar readelf

# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v mailpit="$upstream" '$1 == "mailpit" && $2 == mailpit' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the mailpit $upstream pin did not load"

line=$(ck_pin mailpit) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
archive=$(ck_fetch mailpit "$upstream" "$url" "$sha" "$size" "$file")

# The asset has no top-level folder, so ck_unpack does not fit: check the
# listing (exactly three regular files) before anything is written.
listing=$(tar -tzf "$archive" | LC_ALL=C sort) || ck_die "cannot list $archive"
[ "$listing" = $'LICENSE\nREADME.md\nmailpit' ] ||
  ck_die "the Mailpit archive does not hold exactly LICENSE, README.md and mailpit"
types=$(tar -tvzf "$archive" | cut -c1 | LC_ALL=C sort -u) || ck_die "cannot list $archive"
[ "$types" = - ] || ck_die "the Mailpit archive holds something other than regular files"
mkdir "$work/unpack"
tar -x --no-same-owner -zf "$archive" -C "$work/unpack"

bash "$mailpit_dir/audit.sh" "$work/unpack/mailpit"

tree="$work/runtime"
mkdir -p "$tree/bin" "$tree/licenses"
install -m 755 "$work/unpack/mailpit" "$tree/bin/mailpit"
install -m 644 "$work/unpack/LICENSE" "$tree/licenses/mailpit.txt"

stem="mailpit-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name mailpit --version "$version" --os "$os" --cpu "$cpu" \
  --license MIT
