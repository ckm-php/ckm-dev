#!/usr/bin/env bash
# Repacks the pinned upstream phpMyAdmin release as our runtime archive:
# fetch and verify the pin, unpack its one top folder as the archive root
# (the runtime folder is Nginx's root), drop setup/ and examples/, put our
# vendor_config.php in place, audit the tree statically and pack it with
# ck-release. No phpMyAdmin code is run.

pma_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$pma_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$pma_dir/../php/lib/fetch.sh"

# Upstream's libraries/vendor_config.php that our copy was made from. A new
# upstream version that changes it stops the build until our copy is
# redone from the new file.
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
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid phpMyAdmin version"
upstream=${version%-ck*}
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

# ck_unpack refuses absolute paths, '..', links out of the tree, special
# files and more than one top folder; the folder it moves into place is the
# archive's one top folder, so its contents become the runtime root.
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
