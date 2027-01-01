#!/usr/bin/env bash
# Builds the PostgreSQL archive: verify pins, configure for the build-root prefix, build,
# bundle libedit (with libbsd and libmd) from the pinned Ubuntu debs, set relative library
# paths, audit and pack.

pg_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../php/lib/common.sh
. "$pg_dir/../php/lib/common.sh"
# shellcheck source=../php/lib/fetch.sh
. "$pg_dir/../php/lib/fetch.sh"

if [[ $# -ne 1 || ${1:-} != /* ]]; then
  ck_die "usage: build.sh <absolute empty output directory>"
fi
out=$1
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || ck_die "output directory must be empty: $out"
work=$(mktemp -d "${TMPDIR:-/tmp}/ck-postgresql.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CK_CACHE_DIR="$work/cache"

version=$(cat "$pg_dir/version")
ck_check_release_version 2 "$version" PostgreSQL
upstream=$(ck_release_upstream "$version")
os=$(ck_os)
cpu=$(ck_cpu)
case "$os/$cpu" in
  linux/x86_64) ;;
  *) ck_die "unsupported PostgreSQL build platform: $os/$cpu (D26: Linux only)" ;;
esac
# The tarball has no bison or flex output; g++ builds patchelf.
ck_require_cmd git bzip2 tar make gcc g++ perl bison flex dpkg-deb strip readelf strings ldd jq awk

# PostgreSQL falls back to its baked prefix, which only root can create.
readonly PG_PREFIX="$CK_BUILD_ROOT/postgresql"
# Commit of tag REL_18_7, checked against GitHub's mirror by refresh-pins.sh.
readonly PG_COMMIT=f5c41f6681c910b3f69951bf6fb97c6d74605d25
readonly LIBEDIT_VERSION=3.1-20230828-1build1
readonly LIBBSD_VERSION=0.12.1-1build1.1
readonly LIBMD_VERSION=1.1.0-2build1.1
readonly PATCHELF_VERSION=0.19.3
readonly PG_BUNDLED='libedit.so.2 libbsd.so.0 libmd.so.0'
# shellcheck disable=SC2016 # $ORIGIN is for the loader, not the shell
readonly PG_BIN_RPATH='$ORIGIN/../lib' PG_LIB_RPATH='$ORIGIN'
readonly PG_LICENSE='PostgreSQL AND BSD-3-Clause AND BSD-2-Clause AND ISC AND MIT AND Beerware AND LicenseRef-Public-Domain'

# shellcheck disable=SC2119 # Export all pins, then select the six exact inputs.
ck_pins_load
CK_PINS=$(awk -F '\t' -v pg="$upstream" -v edit="$LIBEDIT_VERSION" -v bsd="$LIBBSD_VERSION" \
  -v md="$LIBMD_VERSION" -v pe="$PATCHELF_VERSION" '
  ($1 == "postgresql" && $2 == pg) || ($1 == "patchelf" && $2 == pe) ||
  ($1 == "libedit2" && $2 == edit) || ($1 == "libedit-dev" && $2 == edit) ||
  ($1 == "libbsd0" && $2 == bsd) || ($1 == "libmd0" && $2 == md)
' <<<"$CK_PINS")
[ "$(printf '%s\n' "$CK_PINS" | grep -c .)" -eq 6 ] ||
  ck_die "the postgresql $upstream, patchelf and libedit, libbsd and libmd pins did not load"

pg_fetch_pin() {
  local line name version url sha size file
  line=$(ck_pin "$1") || exit 1
  IFS=$'\t' read -r name version url sha size _ _ file <<<"$line"
  ck_fetch "$name" "$version" "$url" "$sha" "$size" "$file"
}

pg_soname() {
  LC_ALL=C readelf -dW "$1" | awk '/\(SONAME\)/ { gsub(/[][]/, "", $NF); print $NF }'
}

pg_is_elf() {
  [ -f "$1" ] && [ ! -L "$1" ] && LC_ALL=C readelf -h "$1" >/dev/null 2>&1
}

line=$(ck_pin postgresql) || exit 1
IFS=$'\t' read -r _ _ pg_url pg_sha _ _ _ _ <<<"$line"
archive=$(pg_fetch_pin postgresql)
commit=$(git get-tar-commit-id < <(bzip2 -dc -- "$archive")) ||
  ck_die "the PostgreSQL tarball carries no commit id"
[ "$commit" = "$PG_COMMIT" ] ||
  ck_die "the PostgreSQL tarball was made from commit $commit, expected $PG_COMMIT"
mkdir -p "$work/src" "$work/home"
src="$work/src/postgresql-$upstream"
ck_unpack "$archive" "$src"

# libedit from the pinned debs.
sysroot="$work/sysroot"
mkdir -p "$sysroot"
for name in libedit2 libedit-dev libbsd0 libmd0; do
  deb=$(pg_fetch_pin "$name")
  dpkg-deb -x "$deb" "$sysroot"
done
multiarch="$sysroot/usr/lib/x86_64-linux-gnu"
# Link the shared libedit only.
rm -f -- "$multiarch/libedit.a"
for header in histedit.h editline/readline.h; do
  [ -f "$sysroot/usr/include/$header" ] || ck_die "the libedit-dev package has no $header"
done
for lib in $PG_BUNDLED; do
  [ -f "$multiarch/$lib" ] || ck_die "the pinned packages hold no $lib"
done

jobs=$(ck_jobs)
patchelf_src=$(ck_fetch_unpack patchelf "$work/src")
(cd "$patchelf_src" && env -i PATH=/usr/bin:/bin HOME="$work/home" LC_ALL=C \
  ./configure --disable-dependency-tracking) || ck_die "patchelf: configure failed"
env -i PATH=/usr/bin:/bin HOME="$work/home" LC_ALL=C make -C "$patchelf_src" -j "$jobs" ||
  ck_die "patchelf: make failed"
patchelf="$patchelf_src/src/patchelf"
[ -x "$patchelf" ] || ck_die "patchelf was not built: $patchelf"

# PostgreSQL records CC, flags and configure arguments in pg_config, so the sysroot reaches
# the compiler only through variables it never reads (C_INCLUDE_PATH, LIBRARY_PATH,
# LD_LIBRARY_PATH). LIBRARY_PATH names usr/lib so no host libedit-dev wins.
pg_env=(env -i PATH=/usr/bin:/bin HOME="$work/home" LC_ALL=C TZ=UTC
  C_INCLUDE_PATH="$sysroot/usr/include" LIBRARY_PATH="$sysroot/usr/lib" LD_LIBRARY_PATH="$multiarch")

# Proves the toolchain uses the sysroot's libedit.
probe="$work/probe"
mkdir -p "$probe"
printf '%s\n' '#include <stdio.h>' '#include <editline/readline.h>' \
  'int main(void) { return readline("") == 0; }' >"$probe/probe.c"
(cd "$probe" && "${pg_env[@]}" gcc -H -o probe probe.c -ledit -Wl,--verbose) >"$probe/log" 2>&1 ||
  ck_die "the libedit test link failed: $(tail -n 20 "$probe/log")"
for want in ". $sysroot/usr/include/editline/readline.h" \
  "attempt to open $multiarch/libedit.so succeeded" \
  "found libbsd.so.0 at $multiarch/libbsd.so.0" \
  "found libmd.so.0 at $multiarch/libmd.so.0"; do
  grep -qxF -- "$want" "$probe/log" || ck_die "the libedit test link did not use the sysroot: no '$want'"
done
# No ICU (sonames differ between distributions); builtin C.UTF-8. Host OpenSSL and zlib.
# The app passes its own port and socket folder.
pg_configure=(
  --prefix="$PG_PREFIX"
  --disable-rpath
  --with-ssl=openssl
  --with-zlib
  --with-readline
  --with-libedit-preferred
  --without-icu
)
(cd "$src" && "${pg_env[@]}" ./configure "${pg_configure[@]}") || ck_die "PostgreSQL: configure failed"

config_h="$src/src/include/pg_config.h"
for define in USE_OPENSSL HAVE_LIBZ HAVE_LIBREADLINE HAVE_EDITLINE_READLINE_H; do
  grep -qE "^#define $define 1\$" "$config_h" || ck_die "configure did not set $define"
done
for define in USE_ICU USE_LZ4 USE_ZSTD USE_LLVM HAVE_READLINE_READLINE_H; do
  if grep -qE "^#define $define( |\$)" "$config_h"; then
    ck_die "configure set $define"
  fi
done
libs=$(awk '$1 == "LIBS" && $2 == "=" { $1 = ""; $2 = ""; print }' "$src/src/Makefile.global")
[[ " $libs " == *" -ledit "* && " $libs " != *" -lreadline "* ]] ||
  ck_die "configure did not choose libedit: LIBS =$libs"

"${pg_env[@]}" make -C "$src" -j "$jobs" world-bin
stage="$work/stage"
"${pg_env[@]}" make -C "$src" install-world-bin DESTDIR="$stage"
stray=$(find "$stage" -mindepth 1 ! -path "$stage$PG_PREFIX" ! -path "$stage$PG_PREFIX/*" \
  ! -path "$stage${CK_BUILD_ROOT%/*}" ! -path "$stage$CK_BUILD_ROOT" -print)
[ -z "$stray" ] || ck_die "the install wrote outside $PG_PREFIX: $stray"
tree="$work/runtime"
mv -- "$stage$PG_PREFIX" "$tree"

# Ship only what runs.
rm -rf -- "$tree/include" "$tree/lib/pgxs" "$tree/lib/pkgconfig" "$tree/share/doc"
rm -f -- "$tree"/lib/*.a "$tree/bin/ecpg" "$tree"/lib/libecpg* "$tree"/lib/libpgtypes*

# Real lib/<soname> files, no development links.
for file in "$tree"/lib/*; do
  if [ -L "$file" ] || [ ! -f "$file" ]; then continue; fi
  soname=$(pg_soname "$file")
  if [ -z "$soname" ] || [ "$soname" = "${file##*/}" ]; then continue; fi
  rm -f -- "$tree/lib/$soname"
  mv -- "$file" "$tree/lib/$soname"
done
find "$tree/lib" -maxdepth 1 -type l -delete
links=$(find "$tree" -type l -print)
[ -z "$links" ] || ck_die "the install holds links: $links"

# Bundled libraries stay as packaged; the executable's DT_RPATH finds libbsd and libmd.
for lib in $PG_BUNDLED; do
  [ ! -e "$tree/lib/$lib" ] || ck_die "the install already holds lib/$lib"
  cp -L -- "$multiarch/$lib" "$tree/lib/$lib"
  chmod 0755 "$tree/lib/$lib"
  [ "$(pg_soname "$tree/lib/$lib")" = "$lib" ] || ck_die "the bundled $lib does not carry the soname $lib"
done

# Strip first: strip can break a patchelf-grown file. DT_RPATH so LD_LIBRARY_PATH never wins.
for file in "$tree"/bin/*; do
  pg_is_elf "$file" || ck_die "bin/${file##*/} is not an ELF file"
  strip "$file"
  "$patchelf" --force-rpath --set-rpath "$PG_BIN_RPATH" "$file"
done
for file in "$tree"/lib/*; do
  case " $PG_BUNDLED " in *" ${file##*/} "*) continue ;; esac
  pg_is_elf "$file" || ck_die "lib/${file##*/} is not an ELF file"
  strip --strip-unneeded "$file"
  "$patchelf" --force-rpath --set-rpath "$PG_LIB_RPATH" "$file"
done

mkdir -p "$tree/licenses/postgresql" "$tree/licenses/libedit" "$tree/licenses/libbsd" "$tree/licenses/libmd"
install -m 644 "$src/COPYRIGHT" "$tree/licenses/postgresql/COPYRIGHT"
install -m 644 "$src/src/backend/regex/COPYRIGHT" "$tree/licenses/postgresql/regex-COPYRIGHT"
# src/port and src/common keep notices only in file headers.
notices="$tree/licenses/postgresql/port-common-NOTICES"
(cd "$src/src" && awk '
  FNR == 1 { inside = 0 }
  !inside && /\/\*/ { inside = 1; block = "" }
  inside { block = block $0 "\n" }
  inside && /\*\// {
    inside = 0
    if (block ~ /Redistribution and use|Permission to use|Permission is hereby granted|Boost Software License/)
      printf "==== %s\n%s\n", FILENAME, block
  }
' port/*.[ch] common/*.[ch]) >"$notices"
[ -s "$notices" ] || ck_die "no notice found in src/port and src/common"
chmod 644 "$notices"
install -m 644 "$sysroot/usr/share/doc/libedit2/copyright" "$tree/licenses/libedit/copyright"
install -m 644 "$sysroot/usr/share/doc/libbsd0/copyright" "$tree/licenses/libbsd/copyright"
install -m 644 "$sysroot/usr/share/doc/libmd0/copyright" "$tree/licenses/libmd/copyright"

# shellcheck disable=SC2154 # ImageOS and ImageVersion come from the runner
if [ -n "${ImageOS:-}" ] && [ -n "${ImageVersion:-}" ]; then
  runner="$ImageOS/$ImageVersion"
else
  runner=unknown
fi
bundled='[]'
for pair in libedit2:libedit.so.2 libbsd0:libbsd.so.0 libmd0:libmd.so.0; do
  line=$(ck_pin "${pair%%:*}") || exit 1
  IFS=$'\t' read -r name deb_version url sha _ <<<"$line"
  bundled=$(jq -c --arg file "lib/${pair#*:}" --arg package "$name" --arg version "$deb_version" \
    --arg url "$url" --arg sha256 "$sha" \
    '. + [{file: $file, package: $package, version: $version, deb_url: $url, deb_sha256: $sha256}]' <<<"$bundled")
done
configure_json=$(printf '%s\n' "${pg_configure[@]}" | jq -R . | jq -cs .)
jq -n --arg version "$version" --arg upstream "$upstream" --arg os "$os" --arg cpu "$cpu" \
  --arg runner "$runner" --arg url "$pg_url" --arg sha256 "$pg_sha" --arg commit "$PG_COMMIT" \
  --arg patchelf "$PATCHELF_VERSION" --argjson configure "$configure_json" --argjson bundled "$bundled" '
  {name: "postgresql", version: $version, upstream: $upstream, os: $os, cpu: $cpu,
   runner: $runner, source: {url: $url, sha256: $sha256, commit: $commit},
   configure: $configure, bundled: $bundled, tools: {patchelf: $patchelf}}
' >"$tree/ck-runtime.json"

bash "$pg_dir/audit.sh" "$tree" "$work"

stem="postgresql-$version-$os-$cpu"
ck_release pack "$tree" --out "$out/$stem.tar.gz" --descriptor "$out/$stem.json" \
  --name postgresql --version "$version" --os "$os" --cpu "$cpu" --license "$PG_LICENSE"
