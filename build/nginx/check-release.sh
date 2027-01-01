#!/usr/bin/env bash
# Validates one Nginx release holding exactly the switch's active platforms (D37).

nginx_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$nginx_dir/../php/lib/common.sh"

[ "$#" -eq 1 ] || ck_die "usage: check-release.sh <release-set directory>"
set_dir=$1
version=$(cat "$nginx_dir/version")
ck_check_release_version 3 "$version" Nginx
tag="nginx-$version"
folder="$set_dir/$tag"

platforms=$(bash "$nginx_dir/../platforms.sh" runtime nginx) ||
  ck_die "cannot read the active Nginx platforms from catalog/platforms.json"
files=(SHA256SUMS)
archives=()
for platform in $platforms; do
  # Only known tar.gz platforms.
  [[ $platform =~ ^(linux-x86_64|macos-aarch64)$ ]] || ck_die "unsupported Nginx platform: $platform"
  files+=("$tag-$platform.json" "$tag-$platform.tar.gz")
  archives+=("$tag-$platform.tar.gz")
done

actual=$(find "$set_dir" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
[[ "$actual" == "$tag" && -d "$folder" && ! -L "$folder" ]] || ck_die "unexpected Nginx release set"
actual=$(find "$folder" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
expected=$(printf '%s\n' "${files[@]}" | LC_ALL=C sort)
[[ "$actual" == "$expected" ]] || ck_die "unexpected files for $tag"
for file in "${files[@]}"; do
  [[ -f "$folder/$file" && ! -L "$folder/$file" ]] || ck_die "not a regular release file: $file"
done
# In the switch's order, as nginx-build.yml writes it.
expected=$(cd "$folder" && sha256sum "${archives[@]}")
printf '%s\n' "$expected" | cmp -s - "$folder/SHA256SUMS" || ck_die "wrong SHA256SUMS for $tag"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ck-nginx-release.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
expires=$(date -u -d '+90 days' +%Y-%m-%dT%H:%M:%SZ)
ck_release payload build --releases "$set_dir" --sequence 1 --expires "$expires" --out "$work/check.json"
ck_release assets verify --payload "$work/check.json" --releases "$set_dir"
