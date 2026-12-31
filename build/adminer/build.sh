#!/usr/bin/env bash
# Repacks the pinned upstream Adminer release zip as our runtime archive:
# fetch and verify the pin, check the zip's listing, unpack only what Adminer
# runs from (adminer/ without its development helpers, the Redis driver
# plugin and LICENSE) with upstream's bytes unchanged, put our index.php
# entry beside it, audit the tree statically and pack it with ck-release. No
# Adminer code is run.

adminer_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$adminer_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$adminer_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-adminer.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$adminer_dir/version")
ck_check_release_version 3 "$version" Adminer
upstream=$(ck_release_upstream "$version")
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported Adminer build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd unzip

# shellcheck disable=SC2119 # Export all pins, then select the exact input.
ck_pins_load
CK_PINS=$(awk -F '\t' -v adminer="$upstream" '$1 == "adminer" && $2 == adminer' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 1 ] || ck_die "the adminer $upstream pin did not load"

line=$(ck_pin adminer) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
[ "$file" = "adminer-$upstream.zip" ] || ck_die "unexpected Adminer archive name: $file"
zip=$(ck_fetch adminer "$upstream" "$url" "$sha" "$size" "$file")

# The listing is checked before anything is unpacked: every member sits under
# the one top folder, with no absolute path, backslash or '..', and is a
# folder or a regular file. zipinfo's long listing starts each member's line
# with its mode, whose first letter is its type.
top="adminer-$upstream"
listing=$(unzip -Z1 "$zip") || ck_die "cannot list $zip"
while IFS= read -r member; do
  case "$member" in
    "$top"/*) ;;
    *) ck_die "refusing $zip: a member outside $top/: $member" ;;
  esac
  case "/$member/" in
    *\\* | */../*) ck_die "refusing $zip: an unsafe member path: $member" ;;
  esac
done <<<"$listing"
long=$(unzip -Z "$zip" | sed '1,2d;$d') || ck_die "cannot list $zip"
[ "$(grep -c . <<<"$long")" = "$(grep -c . <<<"$listing")" ] || ck_die "refusing $zip: its two listings disagree"
types=$(cut -c 1 <<<"$long" | LC_ALL=C sort -u | tr -d '\n')
[[ $types == '-d' || $types == '-' ]] || ck_die "refusing $zip: it holds a link or a special entry"

# Upstream's requirement, which the app checks before it offers Adminer.
composer=$(unzip -p "$zip" "$top/composer.json") || ck_die "$zip has no $top/composer.json"
grep -qF '"php": ">=8.0"' <<<"$composer" ||
  ck_die "$top/composer.json no longer requires PHP >=8.0; update the app's minimum and this check"

staging="$work/unzip"
mkdir "$staging"
unzip -qq "$zip" "$top/adminer/*" "$top/plugins/drivers/redis.php" "$top/LICENSE" -d "$staging" ||
  ck_die "cannot unpack $zip"
others=$(find "$staging" ! -type d ! -type f -print)
[ -z "$others" ] || ck_die "refusing $zip: it unpacked something not a folder or regular file: ${others%%$'\n'*}"
src="$staging/$top"

# What the glue relies on (index.php in this folder). A new upstream that
# changes any of it stops the build until the glue is reviewed.
grep -qxF "const VERSION = \"$upstream\";" "$src/adminer/include/version.inc.php" ||
  ck_die "adminer/include/version.inc.php does not name Adminer $upstream"
grep -qF "(function_exists('adminer_object') ? adminer_object() :" "$src/adminer/include/bootstrap.inc.php" ||
  ck_die "adminer/include/bootstrap.inc.php no longer calls adminer_object()"
bundled=$(grep -o 'drivers/[a-z]*\.inc\.php' "$src/adminer/include/bootstrap.inc.php" | LC_ALL=C sort | tr '\n' ' ')
[ "$bundled" = 'drivers/mssql.inc.php drivers/mysql.inc.php drivers/oracle.inc.php drivers/pgsql.inc.php drivers/sqlite.inc.php ' ] ||
  ck_die "Adminer's bundled drivers changed ($bundled); review the driver keys index.php refuses"
ids=$(cat "$src/adminer/drivers/"*.inc.php "$src/plugins/drivers/redis.php" | grep -o 'add_driver("[a-z]*"' | LC_ALL=C sort | tr '\n' ' ')
[ "$ids" = 'add_driver("mssql" add_driver("oracle" add_driver("pgsql" add_driver("redis" add_driver("sqlite" ' ] ||
  ck_die "Adminer's driver ids changed ($ids); review the driver keys index.php refuses"
# shellcheck disable=SC2016 # a literal PHP variable
grep -qF 'SqlDriver::$drivers = array("server" =>' "$src/adminer/drivers/mysql.inc.php" ||
  ck_die "MySQL's driver id is no longer \"server\"; review the driver keys index.php refuses"
[ "$(cat "$src/LICENSE")" = 'Apache License 2.0 or GPL 2.0' ] ||
  ck_die "upstream's LICENSE changed; review the licence in this script and refresh-pins.sh"
grep -qF "Adminer $upstream " "$adminer_dir/CHANGES" || ck_die "build/adminer/CHANGES does not name Adminer $upstream"

# Development helpers, not part of what index.php runs: designs.php is a
# second entry with its own adminer_object().
rm -f -- "$src/adminer/designs.php" "$src/adminer/lang/README.md"

tree="$work/runtime"
mkdir -p "$tree/plugins/drivers" "$tree/licenses/adminer"
mv -- "$src/adminer" "$tree/adminer"
mv -- "$src/plugins/drivers/redis.php" "$tree/plugins/drivers/redis.php"
install -m 644 "$src/LICENSE" "$tree/licenses/adminer/LICENSE"
install -m 644 "$adminer_dir/CHANGES" "$tree/licenses/adminer/CHANGES"
install -m 644 "$adminer_dir/index.php" "$tree/index.php"
# The zip's modes are a mix of FAT and Unix ones; the bytes stay upstream's.
find "$tree" -type d -exec chmod 755 {} +
find "$tree" -type f -exec chmod 644 {} +

bash "$adminer_dir/audit.sh" "$tree"

stem="adminer-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name adminer --version "$version" --os "$os" --cpu "$cpu" \
  --license 'Apache-2.0 OR GPL-2.0-only'
