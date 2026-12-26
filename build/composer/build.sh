#!/usr/bin/env bash
# Repacks the pinned upstream composer.phar as our runtime archive: fetch and
# verify the pin, audit the phar statically, lay out bin/composer.phar with
# Composer's licence, and pack the tree with ck-release. Composer is never
# run here: no PHP is built on the build machine.

composer_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$composer_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$composer_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-composer.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$composer_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid Composer version"
upstream=${version%-ck*}
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported Composer build platform: $os/$cpu (D26: Linux only)" ;;
esac

# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v composer="$upstream" '$1 == "composer" && $2 == composer' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the composer $upstream pin did not load"

line=$(ck_pin composer) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
[ "$file" = composer.phar ] || ck_die "unexpected Composer file name: $file"
phar=$(ck_fetch composer "$upstream" "$url" "$sha" "$size" "$file")

bash "$composer_dir/audit.sh" "$phar"

tree="$work/runtime"
mkdir -p "$tree/bin" "$tree/licenses/composer"
install -m 755 "$phar" "$tree/bin/composer.phar"
install -m 644 "$composer_dir/LICENSE" "$tree/licenses/composer/LICENSE"

stem="composer-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name composer --version "$version" --os "$os" --cpu "$cpu" \
  --license MIT
