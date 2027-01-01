# shellcheck shell=bash
# Builds a library stack from pinned source: source this file, then `ck_deps_build <stack>`.
#
# Each deps/<name>.sh defines ck_dep_<name>, which writes a stamp last and is skipped when
# present. Shared libraries PHP links, static build tools. Call these as plain commands,
# never in `if`, `&&` or `||`, where `set -e` is off.

# Each library returns early if loaded.
# shellcheck source=../lib/common.sh
. "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/fetch.sh
. "$CK_REPO_ROOT/build/php/lib/fetch.sh"
# shellcheck source=/dev/null
. "$CK_REPO_ROOT/build/php/lib/platform-$(ck_os).sh"

ck_dep_version() {
  local pin name version
  pin=$(ck_pin "$1")
  IFS=$'\t' read -r name version _ <<<"$pin"
  if [ "$name" != "$1" ] || [ -z "$version" ]; then
    ck_die "deps: no usable pin for $1"
  fi
  echo "$version"
}

ck_dep_is_built() {
  if [ -e "$CK_DEPS_PREFIX/.stamps/$1-$2" ]; then
    ck_log "deps: $1 $2 already built for $CK_STACK"
    return 0
  fi
  return 1
}

# Removes any old tree first, so each build starts fresh.
ck_dep_unpack() {
  local parent src
  parent=$(ck_src_dir "$CK_STACK")
  ck_log "deps: building $1 $2 for $CK_STACK"
  rm -rf "${parent:?}/$1-$2"
  src=$(ck_fetch_unpack "$1" "$parent")
  [ -d "$src" ] || ck_die "deps: $1: unpacked source is not a folder: $src"
  echo "$src"
}

# Explicit check: bash 3.2 may not stop on a failed subshell.
ck_dep_run() {
  local dir=$1
  shift
  (cd "$dir" && ck_run "$@") || ck_die "deps: $1 failed in $dir"
}

# So a changed archive layout fails clearly.
ck_dep_need() {
  [ -f "$1" ] || ck_die "deps: missing $1 (did the archive layout change?)"
}

# Strips docs and static files, checks what was installed, then stamps. A check with `/` is
# an executable; otherwise a lib/<name>.so.
ck_dep_finish() {
  local name=$1 version=$2 prefix=$CK_DEPS_PREFIX ext check
  shift 2
  ext=$(ck_platform_shlib_ext)
  rm -rf "$prefix/share/man" "$prefix/share/doc" "$prefix/share/gtk-doc" "$prefix/share/info"
  rm -f "$prefix"/lib/*.a "$prefix"/lib/*.la
  for check in "$@"; do
    case "$check" in
      */*) [ -x "$prefix/$check" ] || ck_die "deps: $name did not install $check" ;;
      *) [ -e "$prefix/lib/$check.$ext" ] || ck_die "deps: $name did not install lib/$check.$ext" ;;
    esac
  done
  mkdir -p "$prefix/.stamps"
  echo "$name $version" >"$prefix/.stamps/$name-$version"
  ck_log "deps: $name $version installed for $CK_STACK"
}

# shellcheck source=pkgconf.sh
. "$CK_REPO_ROOT/build/php/deps/pkgconf.sh"
# shellcheck source=patchelf.sh
. "$CK_REPO_ROOT/build/php/deps/patchelf.sh"
# shellcheck source=zlib.sh
. "$CK_REPO_ROOT/build/php/deps/zlib.sh"
# shellcheck source=openssl.sh
. "$CK_REPO_ROOT/build/php/deps/openssl.sh"
# shellcheck source=libxml2.sh
. "$CK_REPO_ROOT/build/php/deps/libxml2.sh"
# shellcheck source=sqlite.sh
. "$CK_REPO_ROOT/build/php/deps/sqlite.sh"
# shellcheck source=oniguruma.sh
. "$CK_REPO_ROOT/build/php/deps/oniguruma.sh"
# shellcheck source=libsodium.sh
. "$CK_REPO_ROOT/build/php/deps/libsodium.sh"
# shellcheck source=icu.sh
. "$CK_REPO_ROOT/build/php/deps/icu.sh"
# shellcheck source=curl.sh
. "$CK_REPO_ROOT/build/php/deps/curl.sh"
# shellcheck source=libpq.sh
. "$CK_REPO_ROOT/build/php/deps/libpq.sh"

# The lock also pins other runtimes' inputs; postgresql is built as libpq only.
ck_stack_builds() {
  local recipe=$1
  if [ "$recipe" = postgresql ]; then recipe=libpq; fi
  [ -f "$CK_REPO_ROOT/build/php/deps/$recipe.sh" ]
}

# Sets the hermetic environment, then builds in dependency order.
ck_deps_build() {
  local os
  ck_check_stack "${1:-}"
  os=$(ck_os)
  ck_hermetic_env "$1"
  ck_platform_env
  ck_pins_load --stack "$1"
  ck_dep_pkgconf
  if [ "$os" = linux ]; then
    ck_dep_patchelf
  fi
  ck_dep_zlib
  ck_dep_openssl
  ck_dep_libxml2
  ck_dep_sqlite
  ck_dep_oniguruma
  ck_dep_libsodium
  ck_dep_icu
  ck_dep_curl
  ck_dep_libpq
  ck_log "deps: stack $1 is ready in $CK_DEPS_PREFIX"
}
