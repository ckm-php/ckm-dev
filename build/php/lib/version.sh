# shellcheck shell=bash
# Our release versions (D24, D43): three dotted numbers (four for MySQL, two
# for PostgreSQL), then a build part, `ck<N>` or a dated `YYYYMMDD-NN`, such
# as 8.5.13-ck3, 8.5.13-20261227-01, 8.4.13.1-ck1 or 18.7-20261230-01. The build scripts, the publish workflows
# and release.sh check versions only through these patterns. They accept a
# subset of what the app's parser (ck_core::version) accepts, never more:
# tests/version-selftest.sh runs them over tests/fixtures/release-versions.tsv,
# which ck-release's tests read too.
#
# Pure, so it can be sourced on its own: it defines two read-only constants
# and two functions, and changes no shell option. Bash 3.2.

if [ -n "${CK_VERSION_SH_LOADED:-}" ]; then
  return 0
fi
CK_VERSION_SH_LOADED=1

# The digit sets are spelled out: in a UTF-8 locale a range such as 0-9 can
# match other scripts' digits, which the app's parser refuses.
# One dotted number: no leading zero, at most 9 digits, so it fits a u32.
readonly CK_VERSION_NUMBER_RE='(0|[123456789][0123456789]{0,8})'
# The build part after the first '-': ck<N> with N from 1, or a date with
# month 01-12 and day 01-31, then a build number 01-99.
readonly CK_VERSION_BUILD_RE='(ck[123456789][0123456789]{0,8}|[0123456789]{4}(0[123456789]|1[012])(0[123456789]|[12][0123456789]|3[01])-(0[123456789]|[123456789][0123456789]))'

# ck_release_version_re <2|3|4>: prints the unanchored pattern of a release
# version with that many dotted numbers (2 is PostgreSQL's alone); callers
# anchor it. It holds groups, so take a version's parts with parameter
# expansion, not BASH_REMATCH.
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

# ck_release_upstream <version>: prints the upstream version, the part before
# the first '-': 8.5.13 for 8.5.13-ck3 or 8.5.13-20261227-01.
ck_release_upstream() {
  printf '%s\n' "${1%%-*}"
}
