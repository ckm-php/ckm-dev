#!/usr/bin/env bash
# Repacks the pinned phpMyAdmin release: one top folder as root, without setup/ and examples/,
# with our vendor_config.php; audit and pack. No phpMyAdmin code runs.

pma_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$pma_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$pma_dir/../php/lib/fetch.sh"

# Upstream's vendor_config.php our copy is based on; a change stops the build.
readonly PMA_UPSTREAM_VENDOR_CONFIG=1c5f8344ff3fdb03ab5679b2535d8eb682a84fccf099e58472a5b87521b3f5c9

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-phpmyadmin.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$pma_dir/version")
ck_check_release_version 3 "$version" phpMyAdmin
upstream=$(ck_release_upstream "$version")
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported phpMyAdmin build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd tar xz sha256sum

# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v pma="$upstream" '$1 == "phpmyadmin" && $2 == pma' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the phpmyadmin $upstream pin did not load"

line=$(ck_pin phpmyadmin) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
[ "$file" = "phpMyAdmin-$upstream-all-languages.tar.xz" ] || ck_die "unexpected phpMyAdmin archive name: $file"
archive=$(ck_fetch phpmyadmin "$upstream" "$url" "$sha" "$size" "$file")

# ck_unpack refuses unsafe paths and links; the top folder becomes the root.
top=$(tar -tf "$archive" | awk -F / '{ print $1 }' | LC_ALL=C sort -u) || ck_die "cannot list $archive"
[ "$top" = "phpMyAdmin-$upstream-all-languages" ] || ck_die "unexpected top folder in $archive: ${top//$'\n'/ }"
tree="$work/runtime"
ck_unpack "$archive" "$tree"

for required in index.php libraries/vendor_config.php vendor/autoload.php libraries/classes/Version.php LICENSE; do
  [[ -f $tree/$required && ! -L $tree/$required ]] || ck_die "the phpMyAdmin archive has no $required"
done
grep -qF "public const VERSION = '$upstream' . VERSION_SUFFIX;" "$tree/libraries/classes/Version.php" ||
  ck_die "libraries/classes/Version.php does not name phpMyAdmin $upstream"
[ "$(sha256sum <"$tree/libraries/vendor_config.php" | cut -d ' ' -f 1)" = "$PMA_UPSTREAM_VENDOR_CONFIG" ] ||
  ck_die "upstream's libraries/vendor_config.php changed; redo build/phpmyadmin/vendor_config.php from it"
grep -qF "phpMyAdmin $upstream " "$pma_dir/CHANGES" || ck_die "build/phpmyadmin/CHANGES does not name phpMyAdmin $upstream"

rm -rf -- "$tree/setup" "$tree/examples"
install -m 644 "$pma_dir/vendor_config.php" "$tree/libraries/vendor_config.php"
mkdir -p "$tree/licenses/phpmyadmin"
install -m 644 "$tree/LICENSE" "$tree/licenses/phpmyadmin/LICENSE"
install -m 644 "$pma_dir/CHANGES" "$tree/licenses/phpmyadmin/CHANGES"

bash "$pma_dir/audit.sh" "$tree"

stem="phpmyadmin-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name phpmyadmin --version "$version" --os "$os" --cpu "$cpu" \
  --license GPL-2.0-only
