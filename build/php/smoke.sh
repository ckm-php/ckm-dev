#!/usr/bin/env bash
# Usage: smoke.sh <root> [<php version>]
#
# Runs a relocated PHP with an empty environment, no ini file and the relocation settings:
# checks the version, the built-in modules, smoke.php with every shared extension loaded, and
# each extension alone. Any "PHP Startup" message fails. Only for our own builds.

if [ -n "${CK_SMOKE_SH_LOADED:-}" ]; then
  return 0
fi
# shellcheck source=lib/common.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"
CK_SMOKE_SH_LOADED=1

readonly CK_SMOKE_PHP="$CK_REPO_ROOT/build/php/smoke/smoke.php"

CK_SMOKE_BASE=()
CK_SMOKE_LOAD=()
CK_SMOKE_EXTS=()

# Output of the last run.
CK_SMOKE_OUT=

ck_smoke_ext_setting() {
  if [ "$2" = opcache ]; then
    printf '%s\n' "zend_extension=$1/ext/opcache.so"
  else
    printf '%s\n' "extension=$2"
  fi
}

# Roots differ when PHP runs in a container.
ck_smoke_args() {
  local seen=$1 host=$2 path name setting sorted cert="$1/etc/ssl/cert.pem"
  CK_SMOKE_BASE=(
    -n
    -d "extension_dir=$seen/ext"
    -d "openssl.cafile=$cert"
    -d "curl.cainfo=$cert"
    -d include_path=.
  )
  CK_SMOKE_EXTS=()
  CK_SMOKE_LOAD=()
  for path in "$host"/ext/*.so; do
    [ -f "$path" ] || continue
    name=${path##*/}
    CK_SMOKE_EXTS+=("${name%.so}")
  done
  [ "${#CK_SMOKE_EXTS[@]}" -gt 0 ] || ck_die "smoke: $host/ext holds no shared extensions"
  # Sorted, as T4 loads them.
  sorted=$(printf '%s\n' "${CK_SMOKE_EXTS[@]}" | LC_ALL=C sort) || ck_die "smoke: sort failed"
  CK_SMOKE_EXTS=()
  while IFS= read -r name; do
    CK_SMOKE_EXTS+=("$name")
  done <<<"$sorted"
  for name in "${CK_SMOKE_EXTS[@]}"; do
    setting=$(ck_smoke_ext_setting "$seen" "$name") || exit 1
    CK_SMOKE_LOAD+=(-d "$setting")
  done
}

ck_smoke_check() {
  local what=$1 status=$2
  if [ -n "$CK_SMOKE_OUT" ]; then printf '%s\n' "$CK_SMOKE_OUT" >&2; fi
  [ "$status" -eq 0 ] || ck_die "smoke: $what exited with $status"
  case "$CK_SMOKE_OUT" in
    *'PHP Startup'*) ck_die "smoke: $what printed a startup error" ;;
  esac
}

# Empty environment except PATH and CK_PHP_EXPECT_*.
ck_smoke_php() {
  local root=$1 status=0
  shift
  ck_log "+ (in $root) bin/php $*"
  CK_SMOKE_OUT=$(cd "$root" && env -i PATH=/usr/bin:/bin \
    CK_PHP_EXPECT_VERSION="${CK_PHP_EXPECT_VERSION:-}" \
    CK_PHP_EXPECT_BUILTIN="${CK_PHP_EXPECT_BUILTIN:-}" \
    "$root/bin/php" "$@" 2>&1) || status=$?
  return "$status"
}

# Reports opcache for "Zend OPcache".
ck_smoke_modules() {
  local line out=''
  while IFS= read -r line; do
    case "$line" in
      '' | '['*']') continue ;;
      'Zend OPcache') line=opcache ;;
    esac
    out="$out$line"$'\n'
  done <<<"$1"
  printf '%s' "$out" | LC_ALL=C tr '[:upper:]' '[:lower:]' | LC_ALL=C sort -u
}

ck_smoke_builtin_equal() {
  local have name missing='' extra='' nl=$'\n' want
  local -a names
  want=$nl
  have=$(ck_smoke_modules "$1") || exit 1
  read -r -a names <<<"$2"
  for name in ${names[@]+"${names[@]}"}; do
    want="$want$name$nl"
    case "$nl$have$nl" in
      *"$nl$name$nl"*) ;;
      *) missing="$missing $name" ;;
    esac
  done
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    case "$want" in
      *"$nl$name$nl"*) ;;
      *) extra="$extra $name" ;;
    esac
  done <<<"$have"
  if [ -n "$missing" ] || [ -n "$extra" ]; then
    ck_die "smoke: php -m differs from the line's built-in list; missing:${missing:- none}; extra:${extra:- none}"
  fi
}

ck_smoke() {
  local root=${1:-} want=${2:-${CK_PHP_EXPECT_VERSION:-}} status name setting module
  case "$root" in
    /*) ;;
    *) ck_die "smoke: the root must be an absolute path: $root" ;;
  esac
  [ -x "$root/bin/php" ] || ck_die "smoke: no bin/php in $root"
  [ -f "$CK_SMOKE_PHP" ] || ck_die "smoke: missing $CK_SMOKE_PHP"
  CK_PHP_EXPECT_VERSION=$want
  ck_smoke_args "$root" "$root"

  status=0
  ck_smoke_php "$root" "${CK_SMOKE_BASE[@]}" -v || status=$?
  ck_smoke_check "php -v" "$status"
  if [ -n "$want" ]; then
    case "$CK_SMOKE_OUT" in
      "PHP $want "*) ;;
      *) ck_die "smoke: php -v does not name PHP $want" ;;
    esac
  fi

  # -n and no extension=, so shared ones do not count.
  status=0
  ck_smoke_php "$root" "${CK_SMOKE_BASE[@]}" -m || status=$?
  ck_smoke_check "php -m" "$status"
  if [ -n "${CK_PHP_EXPECT_BUILTIN:-}" ]; then
    ck_smoke_builtin_equal "$CK_SMOKE_OUT" "$CK_PHP_EXPECT_BUILTIN"
  fi

  status=0
  ck_smoke_php "$root" "${CK_SMOKE_BASE[@]}" "${CK_SMOKE_LOAD[@]}" "$CK_SMOKE_PHP" || status=$?
  ck_smoke_check "smoke.php" "$status"

  for name in "${CK_SMOKE_EXTS[@]}"; do
    setting=$(ck_smoke_ext_setting "$root" "$name") || exit 1
    module=$name
    if [ "$name" = opcache ]; then module='Zend OPcache'; fi
    status=0
    ck_smoke_php "$root" "${CK_SMOKE_BASE[@]}" -d "$setting" \
      -r "exit(extension_loaded('$module') ? 0 : 1);" || status=$?
    ck_smoke_check "loading $name alone" "$status"
  done
  ck_log "smoke: $root passed"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo "usage: smoke.sh <root> [<php version>]" >&2
    exit 2
  fi
  ck_smoke "$@"
fi
