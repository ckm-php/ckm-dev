#!/usr/bin/env bash
# Validate exactly one PostgreSQL release for its one supported platform
# (Linux x86_64), which this checkout's catalog/platforms.json must list as
# active (D37).

pg_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$pg_dir/../php/lib/common.sh"

[ "$#" -eq 1 ] || ck_die "usage: check-release.sh <release-set directory>"
set_dir=$1
platforms=$(bash "$pg_dir/../platforms.sh" runtime postgresql) ||
  ck_die "cannot read the active PostgreSQL platforms from catalog/platforms.json"
[[ $platforms == linux-x86_64 ]] || ck_die "the active PostgreSQL platforms are not exactly linux-x86_64: $platforms"
version=$(cat "$pg_dir/version")
ck_check_release_version 2 "$version" PostgreSQL
tag="postgresql-$version"
folder="$set_dir/$tag"
linux="$tag-linux-x86_64"

actual=$(find "$set_dir" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
[[ "$actual" == "$tag" && -d "$folder" && ! -L "$folder" ]] || ck_die "unexpected PostgreSQL release set"
actual=$(find "$folder" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
expected=$(printf '%s\n' SHA256SUMS "$linux.json" "$linux.tar.gz")
[[ "$actual" == "$expected" ]] || ck_die "unexpected files for $tag"
for file in SHA256SUMS "$linux.json" "$linux.tar.gz"; do
  [[ -f "$folder/$file" && ! -L "$folder/$file" ]] || ck_die "not a regular release file: $file"
done
expected=$(cd "$folder" && sha256sum "$linux.tar.gz")
printf '%s\n' "$expected" | cmp -s - "$folder/SHA256SUMS" || ck_die "wrong SHA256SUMS for $tag"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ck-postgresql-release.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
expires=$(date -u -d '+90 days' +%Y-%m-%dT%H:%M:%SZ)
ck_release payload build --releases "$set_dir" --sequence 1 --expires "$expires" --out "$work/check.json"
ck_release assets verify --payload "$work/check.json" --releases "$set_dir"
