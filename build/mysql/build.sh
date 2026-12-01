#!/usr/bin/env bash
# Builds the MySQL runtime archive from the verified upstream pin: fetch the
# minimal generic tarball, verify its detached GPG signature against the
# pinned MySQL Release Engineering key and its MD5 against the value Oracle
# publishes, unpack it, add the pinned libaio the binary needs on Ubuntu
# 24.04 (the t64 rename), audit the dynamic dependencies, and pack the tree
# with ck-release.

mysql_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$mysql_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$mysql_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-mysql.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$mysql_dir/version")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+-ck[1-9][0-9]*$ ]] || ck_die "invalid MySQL version"
upstream=${version%-ck*}
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported MySQL build platform: $os/$cpu (D26: Linux only)" ;;
esac
ck_require_cmd gpg gpgv tar dpkg-deb

# shellcheck disable=SC2119 # Export all pins, then select the two exact inputs.
ck_pins_load
# Restrict the build to the named input versions even when other pins coexist.
CK_PINS=$(awk -F '\t' -v mysql="$upstream" -v libaio='0.3.113' '
  ($1 == "mysql" && $2 == mysql) || ($1 == "libaio" && $2 == libaio)
' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 2 ] || ck_die "the mysql and libaio pins did not load"

# The upstream archive, checked three ways: the pin's SHA256 and size, the
# detached signature of the pinned release key, and the MD5 Oracle
# publishes on the download page (2026-11-30 refresh of 8.4.13.1).
mysql_file="mysql-$upstream-linux-glibc2.28-x86_64-minimal.tar.xz"
line=$(ck_pin mysql) || exit 1
IFS=$'\t' read -r _ _ url sha size _ _ file <<<"$line"
archive=$(ck_fetch mysql "$upstream" "$url" "$sha" "$size" "$file")
readonly MYSQL_FINGERPRINT=BCA43417C3B485DD128EC6D4B7B3B788A8D3785C
readonly MYSQL_MD5=3cddbb125559af4e109c3203cc9e549c
mkdir -m 700 "$work/gnupg"
curl -q --proto '=https' -fsSL --max-time 60 \
  'https://repo.mysql.com/RPM-GPG-KEY-mysql-2023' -o "$work/key.asc"
gpg --homedir "$work/gnupg" --batch --dearmor -o "$work/key.gpg" < "$work/key.asc"
curl -q --proto '=https' -fsSL --max-time 60 \
  "https://dev.mysql.com/downloads/gpg/?file=$mysql_file&p=23" -o "$work/$mysql_file.asc"
gpgv --homedir "$work/gnupg" --keyring "$work/key.gpg" --status-fd 1 \
  "$work/$mysql_file.asc" "$archive" >"$work/gpgv.log" 2>&1 || {
  cat "$work/gpgv.log" >&2
  ck_die "the MySQL archive signature did not verify"
}
grep -q "VALIDSIG $MYSQL_FINGERPRINT" "$work/gpgv.log" ||
  ck_die "the MySQL archive was signed by an unexpected key"
actual=$(md5sum <"$archive" | cut -d' ' -f1)
[ "$actual" = "$MYSQL_MD5" ] || ck_die "the MySQL archive MD5 does not match the published value"

# libaio: the generic binary needs the pre-t64 soname that Ubuntu 24.04 no
# longer ships. The deb is pinned; the soname inside is verified.
line=$(ck_pin libaio) || exit 1
IFS=$'\t' read -r _ _ libaio_url libaio_sha libaio_size _ _ libaio_file <<<"$line"
deb=$(ck_fetch libaio 0.3.113 "$libaio_url" "$libaio_sha" "$libaio_size" "$libaio_file")
rm -rf "$work/libaio" && mkdir "$work/libaio"
dpkg-deb -x "$deb" "$work/libaio"
libaio_so=$work/libaio/usr/lib/x86_64-linux-gnu/libaio.so.1.0.2
[ -f "$libaio_so" ] || ck_die "the libaio deb did not contain the expected file"

rm -rf "$work/unpack" && mkdir "$work/unpack"
tar -xf "$archive" -C "$work/unpack"
tree="$work/runtime"
mv "$work/unpack"/mysql-*-x86_64-minimal "$tree"
mkdir -p "$tree/lib/private"
cp "$libaio_so" "$tree/lib/private/libaio.so.1"
soname=$(readelf -d "$tree/lib/private/libaio.so.1" | awk '/SONAME/ {print $NF}' | tr -d '[]')
[ "$soname" = "libaio.so.1" ] || ck_die "the bundled libaio does not carry the soname libaio.so.1"
install -m 644 "$tree/LICENSE" "$tree/licenses-mysql.txt" 2>/dev/null || true

bash "$mysql_dir/audit.sh" "$tree/bin/mysqld" "$tree"

stem="mysql-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name mysql --version "$version" --os "$os" --cpu "$cpu" \
  --license 'GPL-2.0-only AND LGPL-2.1-or-later'
