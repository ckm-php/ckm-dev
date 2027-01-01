# shellcheck shell=bash
# Our release versions (D24, D43): dotted numbers (3; MySQL 4, PostgreSQL 2) then `ck<N>` or
# `YYYYMMDD-NN`. They accept a subset of the app's parser, tested by version-selftest.sh.
# Pure and safe to source alone. Bash 3.2.

if [ -n "${CK_VERSION_SH_LOADED:-}" ]; then
  return 0
fi
CK_VERSION_SH_LOADED=1

# Digits are spelled out, since UTF-8 ranges can match other scripts. No leading zero; fits u32.
readonly CK_VERSION_NUMBER_RE='(0|[123456789][0123456789]{0,8})'
# `ck<N>` from 1, or YYYYMMDD-NN.
readonly CK_VERSION_BUILD_RE='(ck[123456789][0123456789]{0,8}|[0123456789]{4}(0[123456789]|1[012])(0[123456789]|[12][0123456789]|3[01])-(0[123456789]|[123456789][0123456789]))'

# Unanchored pattern; it has groups, so use parameter expansion, not BASH_REMATCH.
ck_release_version_re() {
  local n=$CK_VERSION_NUMBER_RE dot='\.'
  case "${1:-}" in
    2) printf '%s\n' "$n$dot$n-$CK_VERSION_BUILD_RE" ;;
    3) printf '%s\n' "$n$dot$n$dot$n-$CK_VERSION_BUILD_RE" ;;
    4) printf '%s\n' "$n$dot$n$dot$n$dot$n-$CK_VERSION_BUILD_RE" ;;
    *)
      printf 'ck-build: error: ck_release_version_re takes 2, 3 or 4, not: %s\n' "${1:-}" >&2
      return 1
      ;;
  esac
}

# The part before the first '-'.
ck_release_upstream() {
  printf '%s\n' "${1%%-*}"
}
