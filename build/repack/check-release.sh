#!/usr/bin/env bash
# Validate exactly one release of a repacked runtime (the shared repack
# workflow pair) for its one supported platform (Linux x86_64), which this
# checkout's catalog/platforms.json must list as active (D37). The name picks
# build/<name>/version, and for Node the major picks build/node/lines/<major>;
# only the names below are repacked.

repack_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$repack_dir/../php/lib/common.sh"

[ "$#" -eq 2 ] || [ "$#" -eq 3 ] ||
  ck_die "usage: check-release.sh <name> <release-set directory> [<node major>]"
name=$1
set_dir=$2
line=${3:-}
# Checked before the name or the major reaches a path.
case "$name" in
  mailpit) title=Mailpit ;;
  composer) title=Composer ;;
  phpmyadmin) title=phpMyAdmin ;;
  adminer) title=Adminer ;;
  node) title=Node.js ;;
  *) ck_die "not a repacked runtime: $name" ;;
esac
if [ "$name" = node ]; then
  case "$line" in
    16 | 18 | 20 | 22 | 24 | 26) ;;
    *) ck_die "not a Node major we build (16, 18, 20, 22, 24, 26): ${line:-none}" ;;
  esac
  version_file="$repack_dir/../node/lines/$line"
  title="Node.js $line"
else
  [ -z "$line" ] || ck_die "$title takes no line: $line"
  version_file="$repack_dir/../$name/version"
fi
platforms=$(bash "$repack_dir/../platforms.sh" runtime "$name") ||
  ck_die "cannot read the active $title platforms from catalog/platforms.json"
[[ $platforms == linux-x86_64 ]] || ck_die "the active $title platforms are not exactly linux-x86_64: $platforms"
version=$(cat "$version_file")
ck_check_release_version 3 "$version" "$title"
if [ "$name" = node ] && [ "${version%%.*}" != "$line" ]; then
  ck_die "build/node/lines/$line names Node $version, not a $line.x version"
fi
tag="$name-$version"
folder="$set_dir/$tag"
linux="$tag-linux-x86_64"

actual=$(find "$set_dir" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
[[ "$actual" == "$tag" && -d "$folder" && ! -L "$folder" ]] || ck_die "unexpected $title release set"
actual=$(find "$folder" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
expected=$(printf '%s\n' SHA256SUMS "$linux.json" "$linux.tar.gz")
[[ "$actual" == "$expected" ]] || ck_die "unexpected files for $tag"
for file in SHA256SUMS "$linux.json" "$linux.tar.gz"; do
  [[ -f "$folder/$file" && ! -L "$folder/$file" ]] || ck_die "not a regular release file: $file"
done
expected=$(cd "$folder" && sha256sum "$linux.tar.gz")
printf '%s\n' "$expected" | cmp -s - "$folder/SHA256SUMS" || ck_die "wrong SHA256SUMS for $tag"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ck-$name-release.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
expires=$(date -u -d '+90 days' +%Y-%m-%dT%H:%M:%SZ)
ck_release payload build --releases "$set_dir" --sequence 1 --expires "$expires" --out "$work/check.json"
ck_release assets verify --payload "$work/check.json" --releases "$set_dir"
