#!/usr/bin/env bash
# Validate exactly one Nginx release holding exactly the active platforms of
# catalog/platforms.json (D37), as this checkout's switch lists them: the
# publish workflow runs it at the candidate's own commit.

nginx_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$nginx_dir/../php/lib/common.sh"

[ "$#" -eq 1 ] || ck_die "usage: check-release.sh <release-set directory>"
set_dir=$1
version=$(cat "$nginx_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid Nginx version"
tag="nginx-$version"
folder="$set_dir/$tag"

platforms=$(bash "$nginx_dir/../platforms.sh" runtime nginx) ||
  ck_die "cannot read the active Nginx platforms from catalog/platforms.json"
[ -n "$platforms" ] || ck_die "no active Nginx platform"
files=(SHA256SUMS)
archives=()
for platform in $platforms; do
  # Only the tar.gz platforms this check knows.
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
# SHA256SUMS lists the archives in the switch's order, as nginx-build.yml writes it.
expected=$(cd "$folder" && sha256sum "${archives[@]}")
printf '%s\n' "$expected" | cmp -s - "$folder/SHA256SUMS" || ck_die "wrong SHA256SUMS for $tag"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ck-nginx-release.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
expires=$(date -u -d '+90 days' +%Y-%m-%dT%H:%M:%SZ)
ck_release payload build --releases "$set_dir" --sequence 1 --expires "$expires" --out "$work/check.json"
ck_release assets verify --payload "$work/check.json" --releases "$set_dir"
