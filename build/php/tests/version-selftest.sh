#!/usr/bin/env bash
# No-network tests of build/php/lib/version.sh:
#   - the release version patterns agree with every row of
#     fixtures/release-versions.tsv, which ck-release's tests check against
#     the app's parser, so the shell never accepts more than the app, under
#     LC_ALL=C and under a UTF-8 locale when one is installed;
#   - ck_release_upstream and common.sh's ck_check_release_version;
#   - no other copy of the build-part pattern, and no suffix strip that only
#     knows -ck builds, is left under build/ or .github/workflows/.
#
# Usage: build/php/tests/version-selftest.sh

set -euo pipefail

TEST_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
LIB="$TEST_DIR/../lib/version.sh"
FIXTURE="$TEST_DIR/fixtures/release-versions.tsv"
REPO_ROOT=$(cd "$TEST_DIR/../../.." && pwd -P)

# It stands alone (release.sh and php-publish.yml source it without
# common.sh), and a second source is a no-op.
# shellcheck source=../lib/version.sh
. "$LIB"
# shellcheck source=../lib/version.sh
. "$LIB"

T_TMP=$(mktemp -d "${TMPDIR:-/tmp}/ck-version-selftest.XXXXXX")
trap 'rm -rf -- "$T_TMP"' EXIT

t_fail() {
  printf 'version-selftest: FAIL: %s\n' "$*" >&2
  exit 1
}

re2=$(ck_release_version_re 2)
re3=$(ck_release_version_re 3)
re4=$(ck_release_version_re 4)

# t_matches <2|3|4> <version>: whether the anchored pattern accepts it.
t_matches() {
  local re
  case "$1" in
    2) re=$re2 ;;
    3) re=$re3 ;;
    4) re=$re4 ;;
    *) t_fail "not 2, 3 or 4: $1" ;;
  esac
  [[ $2 =~ ^${re}$ ]]
}

# t_fixture <locale>: every fixture row agrees with the patterns under
# LC_ALL=<locale>, set in the function's own subshell.
t_fixture() (
  LC_ALL=$1
  export LC_ALL
  verdict='' count='' version='' ok=0 bad=0
  while IFS=$'\t' read -r verdict count version; do
    case "$verdict" in
      '' | '#'*) continue ;;
      ok)
        if t_matches "$count" "$version"; then
          ok=$((ok + 1))
        else
          t_fail "$version ($count numbers) is refused, the fixture says ok"
        fi
        ;;
      bad)
        if t_matches "$count" "$version"; then
          t_fail "$version ($count numbers) is accepted, the fixture says bad"
        else
          bad=$((bad + 1))
        fi
        ;;
      *) t_fail "not a fixture row: $verdict $count $version" ;;
    esac
  done <"$FIXTURE"
  if [ "$ok" -eq 0 ] || [ "$bad" -eq 0 ]; then
    t_fail "the fixture holds $ok ok and $bad bad rows"
  fi
  printf 'version self-test: %s ok and %s bad fixture rows agree (LC_ALL=%s)\n' "$ok" "$bad" "$1"
)

t_fixture C
# In a UTF-8 locale a bracket range can match other scripts' digits; the
# patterns must refuse them there too.
utf8=''
if command -v locale >/dev/null 2>&1; then
  utf8=$(locale -a 2>/dev/null | awk '
    /^en_US\.(UTF-8|utf8)$/ { en = $0 }
    /^C\.(UTF-8|utf8)$/ { c = $0 }
    /\.(UTF-8|utf8)$/ && any == "" { any = $0 }
    END { if (en != "") print en; else if (c != "") print c; else print any }') || utf8=''
fi
if [ -n "$utf8" ]; then
  t_fixture "$utf8"
else
  printf 'version self-test: no UTF-8 locale installed; the fixture ran under LC_ALL=C only\n'
fi

# Shell-only: the anchors hold across a line feed.
if t_matches 3 $'8.5.13-ck3\n'; then t_fail "a trailing line feed is accepted"; fi
if t_matches 3 $'x\n8.5.13-ck3'; then t_fail "a leading line is accepted"; fi
if ck_release_version_re 5 >/dev/null 2>&1; then t_fail "ck_release_version_re 5 is accepted"; fi
if ck_release_version_re 1 >/dev/null 2>&1; then t_fail "ck_release_version_re 1 is accepted"; fi

[ "$(ck_release_upstream 8.5.13-ck3)" = 8.5.13 ] || t_fail "upstream of 8.5.13-ck3"
[ "$(ck_release_upstream 8.5.13-20261227-01)" = 8.5.13 ] || t_fail "upstream of a dated build"
[ "$(ck_release_upstream 8.4.13.1-ck1)" = 8.4.13.1 ] || t_fail "upstream of a four-number version"
[ "$(ck_release_upstream 18.7-20261230-01)" = 18.7 ] || t_fail "upstream of a two-number version"

# ck_check_release_version, through common.sh as the build scripts use it.
t_check() {
  bash -c '. "$1"; ck_check_release_version "$2" "$3" Nginx' _ \
    "$TEST_DIR/../lib/common.sh" "$1" "$2" 2>"$T_TMP/stderr"
}
t_check 3 1.30.8-20261227-01 || t_fail "ck_check_release_version refused a dated version"
t_check 4 8.4.13.1-ck1 || t_fail "ck_check_release_version refused a four-number version"
if t_check 3 1.30.8-ck0; then t_fail "ck_check_release_version accepted ck0"; fi
grep -qF 'invalid Nginx version: 1.30.8-ck0' "$T_TMP/stderr" ||
  t_fail "ck_check_release_version did not name the version: $(cat "$T_TMP/stderr")"
printf 'version self-test: ck_release_upstream and ck_check_release_version OK\n'

# Every version check goes through version.sh: no copy of the build-part
# pattern and no strip that knows only one build shape. The needles are
# written so that this file does not match them.
status=0
(cd "$REPO_ROOT" && grep -rnIE -e 'ck\[1-9\]' -e 'ck\[1234' -e '%[-]ck' build .github/workflows) >"$T_TMP/hits" || status=$?
[ "$status" -le 1 ] || t_fail "the search under build/ and .github/workflows/ failed"
found=0
while IFS= read -r hit; do
  case "$hit" in
    build/php/lib/version.sh:* | build/php/tests/fixtures/*) ;;
    *)
      printf '%s\n' "$hit" >&2
      found=1
      ;;
  esac
done <"$T_TMP/hits"
[ "$found" -eq 0 ] || t_fail "a version pattern outside build/php/lib/version.sh (above); use its helpers"
printf 'version self-test: no copy of the version pattern outside version.sh OK\n'
