#!/usr/bin/env bash
# Build and pack a relocatable Nginx runtime from the verified source pins.

nginx_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$nginx_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$nginx_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-nginx.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$nginx_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid Nginx version"
upstream=${version%-ck*}
pcre_version=10.49
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  macos/aarch64) export MACOSX_DEPLOYMENT_TARGET=12.0 ;;
  *) ck_die "unsupported Nginx build platform: $os/$cpu" ;;
esac

# shellcheck disable=SC2119 # Export all pins, then select the two exact inputs.
ck_pins_load
# Restrict the build to the named input versions even when other pins coexist.
CK_PINS=$(awk -F '\t' -v nginx="$upstream" -v pcre="$pcre_version" '
  ($1 == "nginx" && $2 == nginx) || ($1 == "pcre2" && $2 == pcre)
' <<<"$CK_PINS")
src=$(ck_fetch_unpack nginx "$work/src")
pcre=$(ck_fetch_unpack pcre2 "$work/src")
jobs=$(ck_jobs)
(
  cd "$src"
  # `--with-http_ssl_module` is round 23's requirement: the HTTPS server
  # blocks the generated config carries are nothing without it. The TLS
  # library is the system OpenSSL the host distro ships (the deb's Depends
  # and the audit's allow-list carry it), like the MySQL build's libaio.
  # Linux only for now (D26): macOS HTTPS is deferred with the rest of its
  # round, and the macOS artifact keeps the round-17 module set, so its
  # build and audit stay exactly as they are.
  ssl_flags=(--with-http_ssl_module --with-http_v2_module)
  if [ "$os" != "linux" ]; then
    ssl_flags=()
  fi
  ./configure --prefix=/usr/local/nginx --with-pcre="$pcre" \
    ${ssl_flags[@]+"${ssl_flags[@]}"} \
    --without-http_gzip_module --without-http_auth_basic_module --without-http_ssi_module
  make -j "$jobs"
)

tree="$work/runtime"
mkdir -p "$tree/bin" "$tree/licenses"
install -m 755 "$src/objs/nginx" "$tree/bin/nginx"
install -m 644 "$src/LICENSE" "$tree/licenses/nginx.txt"
install -m 644 "$pcre/LICENCE.md" "$tree/licenses/pcre2.txt"
bash "$nginx_dir/audit.sh" "$tree/bin/nginx" "$os" "$cpu"

stem="nginx-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name nginx --version "$version" --os "$os" --cpu "$cpu" \
  --license 'BSD-2-Clause AND (BSD-3-Clause WITH PCRE2-exception)'
