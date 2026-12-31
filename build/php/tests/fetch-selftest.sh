#!/usr/bin/env bash
# Case snippets are single-quoted on purpose: the child bash expands them.
# shellcheck disable=SC2016
# T5: the pinned fetch and unpack rules of lib/fetch.sh, and the pure checks
# of refresh-pins.sh and of php.sh's patch steps, with no network. A stub
# `curl` serves local files, a stub ck-release prints canned pins and logs
# `lock set` and `lock remove`, and a stub git answers `ls-remote` for the
# branch check and `get-tar-commit-id` for an archive's commit. Every
# case runs in a child bash, so `set -e` behaves as it does in the build
# scripts.
#
# Usage: build/php/tests/fetch-selftest.sh

PHP_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=../lib/common.sh
. "$PHP_DIR/lib/common.sh"
# shellcheck source=../lib/fetch.sh
. "$PHP_DIR/lib/fetch.sh"

T_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/ck-fetch-selftest.XXXXXX")
T_ROOT=$(cd "$T_ROOT" && pwd -P)
trap 'rm -rf -- "$T_ROOT"' EXIT

T_BIN="$T_ROOT/bin"
T_SERVE="$T_ROOT/serve"
T_LOG="$T_ROOT/curl.log"
mkdir "$T_BIN" "$T_SERVE"
: >"$T_LOG"
export CK_CACHE_DIR="$T_ROOT/cache"
export T_SERVE T_LOG
T_PASSED=0
T_PINS=
export T_PINS

# A curl stand-in: checks the flags ck_download must pass, then copies
# $T_SERVE/<last URL segment> to the -o file, or fails like `curl -f`.
cat >"$T_BIN/curl" <<'EOF'
#!/usr/bin/env bash
set -eu
printf '%s\n' "$*" >>"$T_LOG"
[ "$1" = -q ] || { echo "stub curl: -q is not first" >&2; exit 90; }
case " $* " in *" --proto =https "*) ;; *) echo "stub curl: no --proto =https" >&2; exit 90 ;; esac
case " $* " in *" --proto-redir =https "*) ;; *) echo "stub curl: no --proto-redir" >&2; exit 90 ;; esac
out=
while [ "$#" -gt 1 ]; do
  if [ "$1" = -o ]; then out=$2; fi
  shift
done
url=$1
[ -n "$out" ] || { echo "stub curl: no -o" >&2; exit 90; }
[ -f "$T_SERVE/${url##*/}" ] || exit 22
cp "$T_SERVE/${url##*/}" "$out"
EOF
chmod 755 "$T_BIN/curl"

t_fail() {
  printf 'fetch-selftest: FAIL: %s\n' "$*" >&2
  if [ -n "${T_ERR:-}" ]; then
    printf '  stderr of the case:\n%s\n' "$T_ERR" >&2
  fi
  exit 1
}

t_ok() {
  T_PASSED=$((T_PASSED + 1))
  printf 'ok - %s\n' "$*"
}

# t_sh <library> <snippet> [args...]: runs the snippet in a child bash that
# sourced common.sh and <library> (fetch.sh or refresh-pins.sh), with the stub
# curl first on PATH. Sets T_STATUS, T_OUT and T_ERR.
t_sh() {
  local lib=$1 snippet=$2
  shift 2
  T_STATUS=0
  T_OUT=$(PATH="$T_BIN:$PATH" bash -c \
    '. "$0"; . "$1"; CK_PINS=$T_PINS; s=$2; shift 3; eval "$s"' \
    "$PHP_DIR/lib/common.sh" "$lib" "$snippet" _ "$@" 2>"$T_ROOT/stderr") || T_STATUS=$?
  T_ERR=$(cat "$T_ROOT/stderr")
}

t_expect_ok() {
  [ "$T_STATUS" -eq 0 ] || t_fail "$1: exit $T_STATUS, expected 0"
}

# t_expect_fail <case> <text the error must hold>
t_expect_fail() {
  [ "$T_STATUS" -ne 0 ] || t_fail "$1: succeeded, expected a failure"
  case "$T_ERR" in
    *"$2"*) ;;
    *) t_fail "$1: the error does not mention '$2'" ;;
  esac
}

t_curl_calls() {
  wc -l <"$T_LOG" | tr -d ' \t'
}

FETCH="$PHP_DIR/lib/fetch.sh"
REFRESH="$PHP_DIR/refresh-pins.sh"

# Fixtures.
printf 'pinned bytes\n' >"$T_SERVE/demo-1.0.txt"
GOOD_SHA=$(ck_sha256 "$T_SERVE/demo-1.0.txt")
GOOD_SIZE=$(ck_size "$T_SERVE/demo-1.0.txt")
WRONG_SHA=$(printf '%064d' 0)
URL=https://github.com/example/demo/releases/download/v1.0/demo-1.0.txt
CACHED="$CK_CACHE_DIR/demo-1.0/demo-1.0.txt"

place_cached() {
  mkdir -p "$CK_CACHE_DIR/demo-1.0"
  cp "$T_SERVE/demo-1.0.txt" "$CACHED"
}

# --- ck_fetch -------------------------------------------------------------

place_cached
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" "$GOOD_SIZE" demo-1.0.txt
t_expect_ok "cached file"
[ "$T_OUT" = "$CACHED" ] || t_fail "cached file: printed '$T_OUT'"
[ "$(t_curl_calls)" = 0 ] || t_fail "cached file: curl was called"
t_ok "a cached file that matches is used without a download"

t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$WRONG_SHA" "$GOOD_SIZE" demo-1.0.txt
t_expect_fail "cached wrong SHA256" "SHA256 mismatch"
[ ! -e "$CACHED" ] || t_fail "cached wrong SHA256: the file was not deleted"
[ "$(t_curl_calls)" = 0 ] || t_fail "cached wrong SHA256: curl was called"
t_ok "a cached file with a wrong SHA256 is deleted and fails, with no new download"

place_cached
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" $((GOOD_SIZE + 1)) demo-1.0.txt
t_expect_fail "cached wrong size" "size mismatch"
[ ! -e "$CACHED" ] || t_fail "cached wrong size: the file was not deleted"
t_ok "a cached file with a wrong size is deleted and fails"

t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" "$GOOD_SIZE" demo-1.0.txt
t_expect_ok "download"
[ "$T_OUT" = "$CACHED" ] || t_fail "download: printed '$T_OUT'"
cmp -s "$CACHED" "$T_SERVE/demo-1.0.txt" || t_fail "download: wrong contents"
[ "$(t_curl_calls)" = 1 ] || t_fail "download: expected one curl call"
[ "$(ls -A "$CK_CACHE_DIR/demo-1.0")" = demo-1.0.txt ] || t_fail "download: a temporary file was left"
t_ok "a download that matches is moved into the cache"

rm -f "$CACHED"
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$WRONG_SHA" "$GOOD_SIZE" demo-1.0.txt
t_expect_fail "download wrong SHA256" "SHA256 mismatch"
[ -z "$(ls -A "$CK_CACHE_DIR/demo-1.0")" ] || t_fail "download wrong SHA256: a file was left"
t_ok "a download with a wrong SHA256 is deleted and fails"

t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" $((GOOD_SIZE - 1)) demo-1.0.txt
t_expect_fail "download wrong size" "size mismatch"
[ -z "$(ls -A "$CK_CACHE_DIR/demo-1.0")" ] || t_fail "download wrong size: a file was left"
t_ok "a download with a wrong size is deleted and fails"

calls=$(t_curl_calls)
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "http://github.com/x/demo-1.0.txt" "$GOOD_SHA" "$GOOD_SIZE" demo-1.0.txt
t_expect_fail "plain HTTP" "not HTTPS"
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" "$GOOD_SIZE" ../demo-1.0.txt
t_expect_fail "unsafe file name" "not a safe file name"
t_sh "$FETCH" 'ck_fetch "$@"' demo 1.0 "$URL" "$GOOD_SHA" "$GOOD_SIZE" other.txt
t_expect_fail "file name not in URL" "does not end in /other.txt"
[ "$(t_curl_calls)" = "$calls" ] || t_fail "bad pin fields: curl was called"
t_ok "plain HTTP, unsafe file names and mismatched URLs are refused before any download"

# --- ck_pins_load and ck_pin ----------------------------------------------

TAB=$'\t'
pin_line() { # <name> <version> <file> <sha> <size>
  printf '%s\t%s\thttps://github.com/example/%s/releases/download/v%s/%s\t%s\t%s\tMIT\tnone\t%s' \
    "$1" "$2" "$1" "$2" "$3" "$4" "$5" "$3"
}
T_RELEASE_LOG="$T_ROOT/release.log"
: >"$T_RELEASE_LOG"
cat >"$T_BIN/ck-release" <<EOF
#!/usr/bin/env bash
case "\$1 \$2" in
  "lock check") exit 0 ;;
  "lock set" | "lock remove")
    printf '%s\n' "\$*" >>"$T_RELEASE_LOG"
    if [ -n "\${T_LOCK_SET_SEE:-}" ]; then cp -- "\$T_LOCK_SET_SEE" "$T_ROOT/seen-at-lock-set"; fi
    [ -z "\${T_LOCK_SET_FAIL:-}" ] || exit 1
    exit 0
    ;;
  "lock line")
    [ "\$4" = --without-patches-pin ] || { echo "stub ck-release: lock line without --without-patches-pin" >&2; exit 90; }
    cat -- "\$T_LINE_INFO"
    exit 0
    ;;
  "lock export")
    if [ -n "\${T_EXPORT:-}" ]; then
      if [ "\${3:-}" = --line ]; then awk -F '\t' '\$1 == "php"' "\$T_EXPORT"; else cat -- "\$T_EXPORT"; fi
      exit 0
    fi
    ;;
esac
case "\$CK_TEST_RELEASE" in
  two) printf '%s\n%s\n' "$(pin_line demo 1.0 demo-1.0.txt "$GOOD_SHA" "$GOOD_SIZE")" "$(pin_line other 2.0 other-2.0.tar.gz "$GOOD_SHA" 1)" ;;
  empty) ;;
  fail) echo "ck-release: no pins" >&2; exit 1 ;;
esac
EOF
chmod 755 "$T_BIN/ck-release"
export CK_RELEASE_BIN="$T_BIN/ck-release"

CK_TEST_RELEASE=two t_sh "$FETCH" 'ck_pins_load --stack current && ck_pin demo'
t_expect_ok "load and pick a pin"
[ "$T_OUT" = "$(pin_line demo 1.0 demo-1.0.txt "$GOOD_SHA" "$GOOD_SIZE")" ] || t_fail "ck_pin printed '$T_OUT'"
CK_TEST_RELEASE=empty t_sh "$FETCH" 'ck_pins_load --stack current'
t_expect_fail "empty export" "printed no pins"
CK_TEST_RELEASE=fail t_sh "$FETCH" 'ck_pins_load --stack current'
t_expect_fail "failed export" "lock export --stack current failed"
CK_TEST_RELEASE=two t_sh "$FETCH" 'ck_pins_load --stack current && ck_pin missing'
t_expect_fail "missing pin" "no pin for missing"
T_PINS="$(pin_line demo 1.0 a "$GOOD_SHA" 1)"$'\n'"$(pin_line demo 1.1 b "$GOOD_SHA" 1)"
t_sh "$FETCH" 'ck_pin demo'
t_expect_fail "duplicate pin" "2 pins for demo"
T_PINS="demo${TAB}1.0${TAB}https://github.com/x/a${TAB}${GOOD_SHA}${TAB}1${TAB}MIT${TAB}none"
t_sh "$FETCH" 'ck_pin demo'
t_expect_fail "seven fields" "has 7 fields"
T_PINS="demo${TAB}1.0${TAB}${TAB}https://github.com/x/a${TAB}${GOOD_SHA}${TAB}1${TAB}MIT${TAB}a"
t_sh "$FETCH" 'ck_pin demo'
t_expect_fail "empty field" "empty field"
T_PINS=
t_ok "ck_pins_load and ck_pin take one well-formed line and refuse the rest"

# --- ck_unpack ------------------------------------------------------------

SRC="$T_ROOT/src"
OUT="$T_ROOT/out"
mkdir -p "$SRC/top/sub" "$OUT"
printf 'a\n' >"$SRC/top/a.txt"
printf 'b\n' >"$SRC/top/sub/b.txt"
ln -s a.txt "$SRC/top/link-in"
ln -s ../a.txt "$SRC/top/sub/link-up"
printf 'outside\n' >"$SRC/esc"
tar -czf "$T_ROOT/good.tar.gz" -C "$SRC" top

t_sh "$FETCH" 'ck_unpack "$@"' "$T_ROOT/good.tar.gz" "$OUT/good"
t_expect_ok "good archive"
if [ ! -f "$OUT/good/a.txt" ] || [ ! -f "$OUT/good/sub/b.txt" ] || [ ! -L "$OUT/good/sub/link-up" ]; then
  t_fail "good archive: tree not unpacked as expected"
fi
[ -z "$(find "$OUT" -name '.ck-unpack.*')" ] || t_fail "good archive: staging folder left"
t_ok "a well-formed archive unpacks with its top folder as the destination"

t_sh "$FETCH" 'ck_unpack "$@"' "$T_ROOT/good.tar.gz" "$OUT/good"
t_expect_fail "existing destination" "already exists"
t_ok "an existing destination is refused"

# expect_refused <case> <archive> <error text>
expect_refused() {
  t_sh "$FETCH" 'ck_unpack "$@"' "$2" "$OUT/refused"
  t_expect_fail "$1" "$3"
  [ ! -e "$OUT/refused" ] || t_fail "$1: the destination was created"
  [ -z "$(find "$OUT" -name '.ck-unpack.*')" ] || t_fail "$1: staging folder left"
  if [ -e "$OUT/esc" ] || [ -e "$T_ROOT/esc" ]; then
    t_fail "$1: a file escaped"
  fi
}

tar -czPf "$T_ROOT/dotdot.tar.gz" -C "$SRC" top/a.txt top/../esc 2>/dev/null
case "$(tar -tzf "$T_ROOT/dotdot.tar.gz" 2>/dev/null)" in
  *../esc*) ;;
  *) t_fail "fixture: this tar did not store a '..' member" ;;
esac
expect_refused "'..' member" "$T_ROOT/dotdot.tar.gz" "member path with '..'"
t_ok "an archive with a '..' member is refused before anything is written"

mkdir "$T_ROOT/abs"
printf 'x\n' >"$T_ROOT/abs/file"
tar -czPf "$T_ROOT/absolute.tar.gz" "$T_ROOT/abs/file" 2>/dev/null
case "$(tar -tzf "$T_ROOT/absolute.tar.gz" 2>/dev/null)" in
  /*) ;;
  *) t_fail "fixture: this tar did not store an absolute member" ;;
esac
expect_refused "absolute member" "$T_ROOT/absolute.tar.gz" "absolute member path"
t_ok "an archive with an absolute member is refused"

mkdir "$SRC/second"
tar -czf "$T_ROOT/two-tops.tar.gz" -C "$SRC" top second
expect_refused "two top folders" "$T_ROOT/two-tops.tar.gz" "more than one top-level entry"
t_ok "an archive with two top-level entries is refused"

mkdir -p "$T_ROOT/evil/top"
ln -s ../../esc "$T_ROOT/evil/top/out"
tar -czf "$T_ROOT/link-out.tar.gz" -C "$T_ROOT/evil" top
expect_refused "link outside" "$T_ROOT/link-out.tar.gz" "dangling or points outside"
mkdir -p "$T_ROOT/evil2/top"
ln -s / "$T_ROOT/evil2/top/root"
tar -czf "$T_ROOT/link-abs.tar.gz" -C "$T_ROOT/evil2" top
expect_refused "absolute link" "$T_ROOT/link-abs.tar.gz" "absolute link"
mkdir -p "$T_ROOT/evil3/top"
ln -s missing "$T_ROOT/evil3/top/dangling"
tar -czf "$T_ROOT/link-dangling.tar.gz" -C "$T_ROOT/evil3" top
expect_refused "dangling link" "$T_ROOT/link-dangling.tar.gz" "dangling or points outside"
t_ok "links that are absolute, dangling or point outside the tree are refused"

# --- ck_fetch_unpack --------------------------------------------------------

cp "$T_ROOT/good.tar.gz" "$T_SERVE/pkg-3.0.tar.gz"
PKG_SHA=$(ck_sha256 "$T_SERVE/pkg-3.0.tar.gz")
PKG_SIZE=$(ck_size "$T_SERVE/pkg-3.0.tar.gz")
T_PINS=$(pin_line pkg 3.0 pkg-3.0.tar.gz "$PKG_SHA" "$PKG_SIZE")
t_sh "$FETCH" 'ck_fetch_unpack pkg "$1"' "$OUT/stack"
t_expect_ok "fetch and unpack"
if [ "$T_OUT" != "$OUT/stack/pkg-3.0" ] || [ ! -f "$OUT/stack/pkg-3.0/sub/b.txt" ]; then
  t_fail "fetch and unpack: printed '$T_OUT'"
fi
calls=$(t_curl_calls)
t_sh "$FETCH" 'ck_fetch_unpack pkg "$1"' "$OUT/stack"
t_expect_ok "reuse"
if [ "$T_OUT" != "$OUT/stack/pkg-3.0" ] || [ "$(t_curl_calls)" != "$calls" ]; then
  t_fail "reuse: downloaded again"
fi
T_PINS=
t_ok "ck_fetch_unpack fetches, unpacks as <name>-<version> and reuses the folder"

# --- refresh-pins.sh checks -----------------------------------------------

UPPER=$(printf '%s' "$GOOD_SHA" | tr 'a-f' 'A-F')
printf '%s\n' "$GOOD_SHA" >"$T_ROOT/sum-bare"
printf '%s  other.tar.xz\n%s  demo-1.0.txt\n' "$WRONG_SHA" "$UPPER" >"$T_ROOT/sum-multi"
printf '%s *demo-1.0.txt\r\n' "$GOOD_SHA" >"$T_ROOT/sum-star"
printf 'SHA256 (demo-1.0.txt) = %s\n' "$GOOD_SHA" >"$T_ROOT/sum-bsd"
# OpenSSL 1.1.1's .sha256 assets: one bare hash after a space.
printf ' %s\n' "$GOOD_SHA" >"$T_ROOT/sum-lead"
for sum in sum-bare sum-multi sum-star sum-bsd sum-lead; do
  t_sh "$REFRESH" 'ck_sumfile_hash "$@"' "$T_ROOT/$sum" demo-1.0.txt
  t_expect_ok "checksum file $sum"
  [ "$T_OUT" = "$GOOD_SHA" ] || t_fail "checksum file $sum: printed '$T_OUT'"
done
printf '%s  other.tar.xz\n' "$GOOD_SHA" >"$T_ROOT/sum-none"
t_sh "$REFRESH" 'ck_sumfile_hash "$@"' "$T_ROOT/sum-none" demo-1.0.txt
t_expect_fail "checksum file without the file" "no SHA256 for demo-1.0.txt"
printf '%s  demo-1.0.txt\n%s  demo-1.0.txt\n' "$GOOD_SHA" "$WRONG_SHA" >"$T_ROOT/sum-two"
t_sh "$REFRESH" 'ck_sumfile_hash "$@"' "$T_ROOT/sum-two" demo-1.0.txt
t_expect_fail "checksum file with two hashes" "expected one"
t_ok "checksum files: one hash per file name, in each upstream format"

SIGNER=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
PRIMARY=0123456789ABCDEF0123456789ABCDEF01234567
printf '# Only comments: no fingerprint listed yet.\n\n' >"$T_ROOT/placeholder.fingerprints"
t_sh "$REFRESH" 'ck_allowlist_load "$@"' "$T_ROOT/placeholder.fingerprints"
t_expect_fail "placeholder allow-list" "lists no fingerprint"
printf '# owner\n0123 4567 89ab cdef 0123  4567 89AB CDEF 0123 4567  # someone\n' >"$T_ROOT/allow"
printf 'not-a-fingerprint\n' >"$T_ROOT/allow-bad"
t_sh "$REFRESH" 'ck_allowlist_load "$@"' "$T_ROOT/allow-bad"
t_expect_fail "malformed allow-list" "not a 40-hex-digit fingerprint"
t_sh "$REFRESH" 'ck_allowlist_load "$@"' "$T_ROOT/allow"
t_expect_ok "allow-list"
[ "$T_OUT" = "$PRIMARY" ] || t_fail "allow-list: printed '$T_OUT'"

validsig() { # <signer> [primary]
  printf '[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG %s someone\n' "${1: -16}"
  printf '[GNUPG:] VALIDSIG %s 2026-11-01 1793000000 0 4 0 22 10 00 %s\n' "$1" "${2:-}"
}
validsig "$SIGNER" "$PRIMARY" >"$T_ROOT/status-sub"
t_sh "$REFRESH" 'ck_gpg_check_status "$@"' "$T_ROOT/status-sub" "$T_ROOT/allow"
t_expect_ok "subkey signature with an allowed primary"
[ "$T_OUT" = "$PRIMARY" ] || t_fail "status: printed '$T_OUT'"
validsig "$SIGNER" "$SIGNER" >"$T_ROOT/status-other"
t_sh "$REFRESH" 'ck_gpg_check_status "$@"' "$T_ROOT/status-other" "$T_ROOT/allow"
t_expect_fail "signature by a key not on the list" "no valid signature from a key on the allow-list"
{
  validsig "$SIGNER" "$PRIMARY"
  printf '[GNUPG:] BADSIG %s someone\n' "${SIGNER: -16}"
} >"$T_ROOT/status-bad"
t_sh "$REFRESH" 'ck_gpg_check_status "$@"' "$T_ROOT/status-bad" "$T_ROOT/allow"
t_expect_fail "a bad signature next to a good one" "gpgv reported: BADSIG"
{
  printf '[GNUPG:] PLAINTEXT 62 1793000000 old.txt\n'
  validsig "$SIGNER" "$PRIMARY"
} >"$T_ROOT/status-inline"
t_sh "$REFRESH" 'ck_gpg_check_status "$@"' "$T_ROOT/status-inline" "$T_ROOT/allow"
t_expect_fail "an inline-signed message" "expected a detached signature"
t_ok "allow-lists and gpgv status: an allowed key must sign a detached signature, and any bad signature fails"

printf '# why\nNo key on an approved host;  ask the owner.  # note\n' >"$T_ROOT/c.unsigned"
t_sh "$REFRESH" 'ck_unsigned_reason "$@"' "$T_ROOT/c.unsigned" "$T_ROOT/c.gpg"
t_expect_ok "unsigned note"
[ "$T_OUT" = "No key on an approved host; ask the owner." ] || t_fail "unsigned note: printed '$T_OUT'"
printf '# only a comment\n' >"$T_ROOT/empty.unsigned"
t_sh "$REFRESH" 'ck_unsigned_reason "$@"' "$T_ROOT/empty.unsigned" "$T_ROOT/c.gpg"
t_expect_fail "unsigned note without a reason" "gives no reason"
: >"$T_ROOT/c.gpg"
t_sh "$REFRESH" 'ck_unsigned_reason "$@"' "$T_ROOT/c.unsigned" "$T_ROOT/c.gpg"
t_expect_fail "unsigned note next to a keyring" "remove one"
t_ok "an unsigned note needs a reason and no keyring beside it"

# The refresh's host list repeats ck-release's: every host the lock accepts
# must pass here too, or a pin could be refused only at `lock set`.
T_HOSTS=$(sed -n '/^pub const APPROVED_HOSTS/,/^];/s/^ *"\([^"]*\)",$/\1/p' \
  "$PHP_DIR/../../crates/ck-release/src/lock.rs")
[ "$(printf '%s\n' "$T_HOSTS" | grep -c .)" -ge 16 ] || t_fail "could not read APPROVED_HOSTS from lock.rs"
for host in $T_HOSTS; do
  t_sh "$REFRESH" 'ck_refresh_check_host "$@"' "https://$host/a.tar.gz"
  t_expect_ok "approved host $host"
done
t_sh "$REFRESH" 'ck_refresh_check_host "$@"' "https://www.phpmyadmin.net/a.tar.xz"
t_expect_fail "a host the lock does not approve" "host not approved for pins"
t_ok "the refresh accepts every host the lock approves, and refuses another"

if command -v jq >/dev/null 2>&1; then
  printf '{"version":"8.5.12","source":[{"filename":"php-8.5.12.tar.gz","sha256":"%s"},{"filename":"php-8.5.12.tar.xz","sha256":"%s"}]}' \
    "$WRONG_SHA" "$GOOD_SHA" >"$T_ROOT/release.json"
  t_sh "$REFRESH" 'ck_php_json_hash "$@"' "$T_ROOT/release.json" php-8.5.12.tar.xz
  t_expect_ok "php.net JSON"
  [ "$T_OUT" = "$GOOD_SHA" ] || t_fail "php.net JSON: printed '$T_OUT'"
  t_sh "$REFRESH" 'ck_php_json_hash "$@"' "$T_ROOT/release.json" php-8.5.12.tar.bz2
  t_expect_fail "php.net JSON without the file" "no single sha256"
  t_ok "php.net's release JSON gives the hash of the named file"
else
  printf 'skip - php.net JSON check (jq is not installed)\n'
fi

T_STATUS=0
T_ERR=$(CI=true bash "$REFRESH" php 8.5.12 2>&1 >/dev/null) || T_STATUS=$?
t_expect_fail "refresh in CI" "does not run in CI"
t_ok "refresh-pins.sh refuses to run in CI"

# One whole refresh with the stubs: a matching .sha256 asset reaches
# `lock set` as sha256-file; a mismatch never calls it. CI is unset for the
# child only, since every tool it calls here is a stub.
ONIG=onig-6.9.10.tar.gz
ONIG_URL=https://github.com/kkos/oniguruma/releases/download/v6.9.10/$ONIG
cp "$T_ROOT/good.tar.gz" "$T_SERVE/$ONIG"
ONIG_SHA=$(ck_sha256 "$T_SERVE/$ONIG")
ONIG_SIZE=$(ck_size "$T_SERVE/$ONIG")
refresh_onig() {
  T_STATUS=0
  T_OUT=$(env -u CI -u GITHUB_ACTIONS PATH="$T_BIN:$PATH" TMPDIR="$T_ROOT" \
    bash "$REFRESH" oniguruma 6.9.10 2>"$T_ROOT/stderr") || T_STATUS=$?
  T_ERR=$(cat "$T_ROOT/stderr")
}
printf '%s  %s\n' "$ONIG_SHA" "$ONIG" >"$T_SERVE/$ONIG.sha256"
refresh_onig
t_expect_ok "refresh oniguruma"
[ "$(cat "$T_RELEASE_LOG")" = "lock set oniguruma 6.9.10 --url $ONIG_URL --sha256 $ONIG_SHA --size $ONIG_SIZE --license BSD-2-Clause --signature sha256-file" ] ||
  t_fail "refresh oniguruma: lock set was called as '$(cat "$T_RELEASE_LOG")'"
case "$T_OUT" in
  *"checked: sha256 matches $ONIG_URL.sha256"*) ;;
  *) t_fail "refresh oniguruma: the report does not name the checksum file" ;;
esac
: >"$T_RELEASE_LOG"
printf '%s  %s\n' "$WRONG_SHA" "$ONIG" >"$T_SERVE/$ONIG.sha256"
refresh_onig
t_expect_fail "refresh with a wrong .sha256" ".sha256 gives $WRONG_SHA"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "refresh with a wrong .sha256: lock set was called"
[ -z "$(find "$T_ROOT" -maxdepth 1 -name 'ck-refresh.*')" ] || t_fail "refresh: temporary folder left"
t_ok "a refresh records a pin only after its second channel matches"

# --- php-patches checks ---------------------------------------------------
# Small trees stand in for the php-src tag, the php.net tarball (the tag
# plus a generated file) and Remi's branch (a change, a new file in a new
# folder, a deletion, a new test and a binary test fixture).
PT="$T_ROOT/pt"
mkdir -p "$PT/tag/main" "$PT/tag/ext/x/tests"
printf 'int a;\nint b;\n' >"$PT/tag/main/a.c"
printf 'old\n' >"$PT/tag/old.c"
printf 'NEWS\n' >"$PT/tag/NEWS"
ln -s a.c "$PT/tag/main/link.c"
cp -pR "$PT/tag" "$PT/tarball"
printf 'generated\n' >"$PT/tarball/configure"
cp -pR "$PT/tag" "$PT/branch"
printf 'int a;\nint b2;\n' >"$PT/branch/main/a.c"
rm "$PT/branch/old.c"
mkdir -p "$PT/branch/ext/y"
printf 'new\n' >"$PT/branch/ext/y/new.c"
printf -- '--TEST--\nx\n' >"$PT/branch/ext/x/tests/gh1.phpt"
printf 'a\000b' >"$PT/branch/ext/x/tests/fixture.bin"
printf 'NEWS\n- Fixed GHSA-6mvj-rw88-vq2q (x). (CVE-2026-151113)\n' >"$PT/branch/NEWS"

derive() { # <tag> <tarball> <branch> <work>
  t_sh "$REFRESH" 'mkdir "$4" && ck_patch_derive "$@"' "$@"
}
derive "$PT/tag" "$PT/tarball" "$PT/branch" "$PT/w1"
t_expect_ok "derive a patch"
grep -qx -- '+++ b/ext/y/new.c' "$PT/w1/patch" || t_fail "derive: no new file in the patch"
grep -qx -- '+++ /dev/null' "$PT/w1/patch" || t_fail "derive: no deletion in the patch"
if grep -q configure "$PT/w1/patch"; then t_fail "derive: the patch touches a generated file"; fi
[ "$(cat "$PT/w1/excluded")" = ext/x/tests/fixture.bin ] ||
  t_fail "derive: excluded '$(cat "$PT/w1/excluded")'"
if [ -e "$PT/w1/applied/old.c" ] || [ ! -f "$PT/w1/applied/ext/y/new.c" ] || [ ! -f "$PT/w1/applied/configure" ]; then
  t_fail "derive: the patched tarball is not the branch plus its generated file"
fi
derive "$PT/tag" "$PT/tarball" "$PT/branch" "$PT/w2"
t_expect_ok "derive again"
cmp -s "$PT/w1/patch" "$PT/w2/patch" || t_fail "derive: the same trees gave another patch"
t_ok "the patch carries changes, new files and deletions, applies as the build applies it, and is the same bytes each time"

cp -pR "$PT/tarball" "$PT/tarball-other"
printf 'int c;\n' >>"$PT/tarball-other/main/a.c"
derive "$PT/tag" "$PT/tarball-other" "$PT/branch" "$PT/w3"
t_expect_fail "a tarball that is not the tag" "is not the tag's tree plus generated files"
cp -pR "$PT/w1/applied" "$PT/applied-other"
printf 'int c;\n' >>"$PT/applied-other/main/a.c"
t_sh "$REFRESH" 'ck_tree_manifest "$1" "$2" && ck_patch_tree_check "$2" "$3" "$4" "$5"' \
  "$PT/applied-other" "$PT/m-applied-other" "$PT/w1/m-branch" "$PT/w1/generated" "$PT/w1/excluded"
t_expect_fail "a patched tree that is not the branch" "is not the branch tree"
case "$T_ERR" in
  *"differs from the branch: main/a.c"*) ;;
  *) t_fail "tree mismatch: the error does not name main/a.c" ;;
esac
cp -pR "$PT/branch" "$PT/branch-blob"
printf 'a\000b' >"$PT/branch-blob/main/blob.bin"
derive "$PT/tag" "$PT/tarball" "$PT/branch-blob" "$PT/w4"
t_expect_fail "a binary file outside tests" "cannot carry"
t_ok "a tree mismatch, a tarball that is not the tag, and a binary file outside tests are refused"

printf 'cve-2026-151113 ghsa-6MVJ-rw88-vq2q\nCVE-2026-129474 (GHSA-8mjj-2r7p-4hg2)\n' >"$PT/ids"
ids_check() { # <waived.txt>
  t_sh "$REFRESH" 'ck_ids_extract "$1" >"$4/news-ids" && ck_ids_extract "$2" >"$4/source-ids" &&
    ck_waivers_load "$3" >"$4/waived-ids" &&
    ck_ids_check "$4/news-ids" "$4/source-ids" "$4/waived-ids" "$3"' \
    "$PT/w1/applied/NEWS" "$PT/ids" "$1" "$PT"
}
ids_check "$PT/no-waivers.txt"
t_expect_fail "an id NEWS lacks" "CVE-2026-129474"
case "$T_ERR" in
  *GHSA-8mjj-2r7p-4hg2*) ;;
  *) t_fail "missing id: the error does not name the GHSA id" ;;
esac
case "$T_ERR" in
  *CVE-2026-151113*) t_fail "missing id: an id in NEWS (written in another case) is reported" ;;
esac
printf '# owner, with the reason\nCVE-2026-129474 only 8.5 has the affected code\nGHSA-8mjj-2r7p-4hg2 same fix\n' \
  >"$PT/waived.txt"
ids_check "$PT/waived.txt"
t_expect_ok "waived ids"
case "$T_OUT" in
  *"waived ($PT/waived.txt): CVE-2026-129474 GHSA-8mjj-2r7p-4hg2"*) ;;
  *) t_fail "waived ids: the report does not list them: $T_OUT" ;;
esac
printf 'CVE-2026-129474\n' >"$PT/waived-bare.txt"
ids_check "$PT/waived-bare.txt"
t_expect_fail "a waiver without a reason" "has no reason"
t_ok "an id a cross-check lists must be in NEWS or waived with a reason"

printf 'no ids here\n' >"$PT/ids-none"
t_sh "$REFRESH" 'ck_ids_source_count "$1" "$2"' "$PT/ids" "$PT/ids"
t_expect_ok "ids in a source"
[ "$T_OUT" = 4 ] || t_fail "ids in a source: counted '$T_OUT'"
t_sh "$REFRESH" 'ck_ids_source_count "$1" "$2"' "$PT/ids-none" https://github.com/x/ids
t_expect_fail "a source with no id" "--ids https://github.com/x/ids mentions no CVE or GHSA id"
t_ok "each --ids source must name an id, and its count is reported"

# A stub git answers ls-remote with T_GIT_OUT as it is, else T_GIT_HEAD as
# the branch's head, with nothing when both are unset, and fails with
# T_GIT_FAIL. It refuses a call that reads the user's git config.
T_GITBIN="$T_ROOT/gitbin"
mkdir "$T_GITBIN"
cat >"$T_GITBIN/git" <<'GIT'
#!/usr/bin/env bash
# A GitHub archive's commit: the head the case set.
if [ "$1" = get-tar-commit-id ]; then
  cat >/dev/null
  printf '%s\n' "$T_GIT_HEAD"
  exit 0
fi
[ "$1" = ls-remote ] || { echo "stub git: only ls-remote and get-tar-commit-id" >&2; exit 90; }
if [ "${GIT_CONFIG_GLOBAL:-}" != /dev/null ] || [ -z "${GIT_CONFIG_NOSYSTEM:-}" ]; then
  echo "stub git: the user's config is read" >&2
  exit 91
fi
[ -z "${T_GIT_FAIL:-}" ] || { echo "stub git: unreachable" >&2; exit 128; }
[ -z "${T_GIT_OUT:-}" ] || { printf '%s\n' "$T_GIT_OUT"; exit 0; }
[ -z "${T_GIT_HEAD:-}" ] || printf '%s\t%s\n' "$T_GIT_HEAD" "${!#}"
GIT
chmod 755 "$T_GITBIN/git"
HEAD_HEX=fedcba9876543210fedcba9876543210fedcba98
OTHER_HEX=0000000000000000000000000000000000000001
with_git() { # <snippet> [args...]
  PATH="$T_GITBIN:$PATH" t_sh "$REFRESH" "$@"
}
T_GIT_HEAD=$HEAD_HEX with_git 'ck_security_branch_head "$1"' 8.2
t_expect_ok "a branch head"
[ "$T_OUT" = "$HEAD_HEX" ] || t_fail "a branch head: printed '$T_OUT'"
with_git 'ck_security_branch_head "$1"' 8.2
t_expect_ok "no branch"
[ -z "$T_OUT" ] || t_fail "no branch: printed '$T_OUT'"
T_GIT_FAIL=1 with_git 'ck_security_branch_head "$1"' 8.2
t_expect_fail "git cannot read the heads" "cannot read the branch heads"
calls=$(t_curl_calls)
T_GIT_HEAD=$HEAD_HEX with_git 'ck_patches_main "$@"' 8.2 --none --ids "$PT/ids"
t_expect_fail "--none while the branch exists" 'set "branch": "PHP-8.2-security-backports" for 8.2 in catalog/php-lines.json'
T_GIT_FAIL=1 with_git 'ck_patches_main "$@"' 8.2 --none --ids "$PT/ids"
t_expect_fail "--none when git fails" "cannot read the branch heads"
with_git 'ck_patches_main "$@"' 8.2 --commit "$HEAD_HEX" --ids "$PT/ids"
t_expect_fail "--commit with no branch" "a line without one takes --none"
T_GIT_HEAD=$HEAD_HEX with_git 'ck_patches_main "$@"' 8.2 --commit "$OTHER_HEX" --ids "$PT/ids"
t_expect_fail "--commit that is not the head" "is $HEAD_HEX, not $OTHER_HEX"
[ "$(t_curl_calls)" = "$calls" ] || t_fail "the branch check: a download ran first"
t_ok "--none needs the branch to be absent, --commit its head, before any download"

# php-patches-head: the read release.sh makes, and nothing else.
T_GIT_HEAD=$HEAD_HEX with_git 'ck_refresh_main "$@"' php-patches-head 8.2
t_expect_ok "php-patches-head"
[ "$T_OUT" = "$HEAD_HEX" ] || t_fail "php-patches-head: printed '$T_OUT'"
with_git 'ck_refresh_main "$@"' php-patches-head 8.2
t_expect_ok "php-patches-head with no branch"
[ -z "$T_OUT" ] || t_fail "php-patches-head with no branch: printed '$T_OUT'"
with_git 'ck_refresh_main "$@"' php-patches-head 8
t_expect_fail "php-patches-head on a malformed line" "not a PHP line"
T_GIT_FAIL=1 with_git 'ck_refresh_main "$@"' php-patches-head 8.2
t_expect_fail "php-patches-head when git fails" "cannot read the branch heads"
t_ok "php-patches-head prints the branch head or nothing, and fails when git does"

# The tag the php-src archive is checked against: the peeled commit of an
# annotated tag, else a plain tag's own.
TAG_OBJ=1111111111111111111111111111111111111111
T_GIT_OUT=$(printf '%s\trefs/tags/php-8.1.34\n%s\trefs/tags/php-8.1.34^{}' "$TAG_OBJ" "$HEAD_HEX") \
  with_git 'ck_php_tag_commit "$1"' 8.1.34
t_expect_ok "an annotated tag"
[ "$T_OUT" = "$HEAD_HEX" ] || t_fail "an annotated tag: printed '$T_OUT', not the peeled commit"
T_GIT_OUT=$(printf '%s\trefs/tags/php-8.1.34' "$HEAD_HEX") with_git 'ck_php_tag_commit "$1"' 8.1.34
[ "$T_OUT" = "$HEAD_HEX" ] || t_fail "a plain tag: printed '$T_OUT'"
T_GIT_OUT=$(printf '%s\trefs/tags/php-8.1.340' "$HEAD_HEX") with_git 'ck_php_tag_commit "$1"' 8.1.34
t_expect_fail "another tag only" "has no tag php-8.1.34"
with_git 'ck_php_tag_commit "$1"' 8.1.34
t_expect_fail "no tag" "has no tag php-8.1.34"
T_GIT_FAIL=1 with_git 'ck_php_tag_commit "$1"' 8.1.34
t_expect_fail "git cannot read the tags" "cannot read the tags"
if ! grep -q 'tag_commit=$(ck_php_tag_commit "$version")' "$REFRESH" ||
  ! grep -q '\[ "$t_commit" = "$tag_commit" \] ||' "$REFRESH"; then
  t_fail "ck_patches_main no longer compares the tag archive's commit with the tag"
fi
t_ok "the tag archive's commit is compared with the commit the tag names"

# The patch is in place before its pin is set, and a failed pin puts the
# previous patch (or none) back.
PI="$T_ROOT/install"
mkdir -p "$PI/line"
printf 'new patch\n' >"$PI/new.patch"
printf 'old patch\n' >"$PI/line/0000-security.patch"
NEW_PATCH_SHA=$(ck_sha256 "$PI/new.patch")
install_patch() {
  t_sh "$REFRESH" 'ck_security_patch_install "$@"' "$PI/new.patch" "$PI/line" 8.1.34 "$HEAD_HEX" \
    "https://github.com/remicollet/php-src-security/archive/$HEAD_HEX.tar.gz" "$GOOD_SHA" 1
}
: >"$T_RELEASE_LOG"
T_LOCK_SET_FAIL=1 T_LOCK_SET_SEE="$PI/line/0000-security.patch" install_patch
t_expect_fail "a pin that fails" "lock set failed"
cmp -s "$T_ROOT/seen-at-lock-set" "$PI/new.patch" || t_fail "a failed pin: the new patch was not in place at lock set"
[ "$(cat "$PI/line/0000-security.patch")" = 'old patch' ] || t_fail "a failed pin: the previous patch is not back"
[ "$(ls -A "$PI/line")" = 0000-security.patch ] || t_fail "a failed pin left files: $(ls -A "$PI/line")"
: >"$T_RELEASE_LOG"
install_patch
t_expect_ok "a pin that succeeds"
cmp -s "$PI/line/0000-security.patch" "$PI/new.patch" || t_fail "a pin that succeeds: the patch is not the new one"
grep -q -- "--patch-sha256 $NEW_PATCH_SHA\$" "$T_RELEASE_LOG" ||
  t_fail "lock set was not given the patch's SHA256: $(cat "$T_RELEASE_LOG")"
[ "$(ls -A "$PI/line")" = 0000-security.patch ] || t_fail "a pin that succeeds left files: $(ls -A "$PI/line")"
rm "$PI/line/0000-security.patch"
T_LOCK_SET_FAIL=1 install_patch
t_expect_fail "a first pin that fails" "lock set failed"
[ -z "$(ls -A "$PI/line")" ] || t_fail "a failed first pin left files: $(ls -A "$PI/line")"
t_ok "the security patch goes in before its pin, with its SHA256, and a failed pin restores the previous patch"

# --- php-backport, and php-patches with a backport -------------------------
# A copy of refresh-pins.sh and its libraries, so its patches folder is a
# temporary one. Line 8.1 (php 8.1.34) names Remi's branch and has no
# php-patches pin yet; the trees stand in for the php-src tag, the php.net
# tarball and the branch, which changes main/a.c and NEWS.
BP="$T_ROOT/bp"
mkdir -p "$BP/php/lib" "$BP/php/patches/8.1" "$BP/tag/php-src-php-8.1.34/main"
cp "$PHP_DIR/refresh-pins.sh" "$BP/php/"
cp "$PHP_DIR/lib/"*.sh "$BP/php/lib/"
BP_REFRESH="$BP/php/refresh-pins.sh"
BP_DIR="$BP/php/patches/8.1"
BP_TAG="$BP/tag/php-src-php-8.1.34"
printf 'int a;\nint b;\n' >"$BP_TAG/main/a.c"
printf 'x\n' >"$BP_TAG/main/b.c"
printf 'NEWS\n' >"$BP_TAG/NEWS"
mkdir -p "$BP/tarball" "$BP/branch"
cp -pR "$BP_TAG" "$BP/tarball/php-8.1.34"
printf 'generated\n' >"$BP/tarball/php-8.1.34/configure"
cp -pR "$BP_TAG" "$BP/branch/php-src-security-$HEAD_HEX"
printf 'int a;\nint b2;\n' >"$BP/branch/php-src-security-$HEAD_HEX/main/a.c"
printf 'NEWS\n- Fixed CVE-2026-151113\n' >"$BP/branch/php-src-security-$HEAD_HEX/NEWS"
tar -czf "$T_SERVE/php-8.1.34.tar.gz" -C "$BP/tag" php-src-php-8.1.34
tar -czf "$T_SERVE/php-8.1.34-dist.tar.gz" -C "$BP/tarball" php-8.1.34
tar -czf "$T_SERVE/$HEAD_HEX.tar.gz" -C "$BP/branch" "php-src-security-$HEAD_HEX"
BP_PIN=$(pin_line php 8.1.34 php-8.1.34-dist.tar.gz "$(ck_sha256 "$T_SERVE/php-8.1.34-dist.tar.gz")" \
  "$(ck_size "$T_SERVE/php-8.1.34-dist.tar.gz")")
printf '%s\n' "$BP_PIN" >"$BP/export"
export T_EXPORT="$BP/export" T_LINE_INFO="$BP/line-info"
line_info() { # [<backport id> <sha256>]
  printf 'line\t8.1\nphp\t8.1.34\nbackports_branch\tPHP-8.1-security-backports\n'
  printf 'backports_commit\tnone\nsecurity_patch_sha256\tnone\n'
  if [ "$#" -eq 2 ]; then printf 'backport\t%s %s\n' "$1" "$2"; fi
}
line_info >"$T_LINE_INFO"

ALMA=ba744c7d3989a5b15589d4ec421d113d507d8ee8
ALMA_FILE=php-cve-2026-129474.patch
ALMA_URL=https://git.almalinux.org/rpms/php/raw/commit/$ALMA/SOURCES/$ALMA_FILE
BP_TARGET="$BP_DIR/0001-cve-2026-129474.patch"
printf -- 'Subject: Fix GHSA-8mjj-2r7p-4hg2\n\n--- a/main/b.c\n+++ b/main/b.c\n@@ -1 +1 @@\n-x\n+y\n' >"$BP/good.patch"
printf -- '--- a/main/b.c\n+++ b/main/b.c\n@@ -1 +1 @@\n-z\n+y\n' >"$BP/stale.patch"
printf -- '--- a/main/a.c\n+++ b/main/a.c\n@@ -1,2 +1,2 @@\n int a;\n-int b;\n+int c;\n' >"$BP/a.patch"
printf 'Patch501: %s\n%%changelog\n- fix GHSA-8mjj-2r7p-4hg2 (CVE-2026-129474)\n' "$ALMA_FILE" >"$BP/good.spec"
printf 'Patch501: php-cve-2026-12947.patch\n- fix CVE-2026-129474\n' >"$BP/other.spec"
backport() { # <args...>
  TMPDIR="$T_ROOT" t_sh "$BP_REFRESH" 'ck_backport_main "$@"' 8.1 "$@"
}
# expect_untouched <case>: nothing written and no pin set.
expect_untouched() {
  [ -z "$(ls -A "$BP_DIR")" ] || t_fail "$1: files were written: $(ls -A "$BP_DIR")"
  [ ! -s "$T_RELEASE_LOG" ] || t_fail "$1: the lock was called: $(cat "$T_RELEASE_LOG")"
}
: >"$T_RELEASE_LOG"

calls=$(t_curl_calls)
backport --url "https://github.com/almalinux/php/raw/$ALMA/SOURCES/$ALMA_FILE" --id CVE-2026-129474
t_expect_fail "a backport from another host" "--url must be https://git.almalinux.org/rpms/php/raw/commit/"
backport --url "https://git.almalinux.org/rpms/php/raw/branch/a9-stream-8.1/SOURCES/$ALMA_FILE" --id CVE-2026-129474
t_expect_fail "a backport from a branch" "(a commit, never a branch)"
backport --url "$ALMA_URL" --id CVE-2026-1
t_expect_fail "a backport with a bad id" "not a CVE or GHSA id"
[ "$(t_curl_calls)" = "$calls" ] || t_fail "a refused backport URL: a download ran"
expect_untouched "refused backport arguments"
t_ok "php-backport takes only a commit URL on git.almalinux.org and a CVE or GHSA id, before any download"

cp "$BP/good.patch" "$T_SERVE/$ALMA_FILE"
cp "$BP/other.spec" "$T_SERVE/php.spec"
backport --url "$ALMA_URL" --id CVE-2026-129474
t_expect_fail "a spec that does not list the patch" "has no Patch<N>: $ALMA_FILE line"
expect_untouched "a spec that does not list the patch"
cp "$BP/good.spec" "$T_SERVE/php.spec"
cp "$BP/stale.patch" "$T_SERVE/$ALMA_FILE"
backport --url "$ALMA_URL" --id CVE-2026-129474
t_expect_fail "a backport that does not apply" "0001-cve-2026-129474.patch does not apply with no fuzz on the php.net tarball"
expect_untouched "a backport that does not apply"
t_ok "a backport is refused, with nothing written, when the spec does not list it or it does not apply"

cp "$BP/good.patch" "$T_SERVE/$ALMA_FILE"
GOOD_BP_SHA=$(ck_sha256 "$BP/good.patch")
printf 'Patch501: %s\n- fix CVE-2026-129474\n' "$ALMA_FILE" >"$T_SERVE/php.spec"
backport --url "$ALMA_URL" --id GHSA-8mjj-2r7p-4hg2
t_expect_fail "a spec that names another id" "does not name GHSA-8mjj-2r7p-4hg2"
expect_untouched "a spec that names another id"
printf 'Patch501: %s\n- fix CVE-2026-129474\n- fix CVE-2026-11111\n' "$ALMA_FILE" >"$T_SERVE/php.spec"
backport --url "$ALMA_URL" --id CVE-2026-11111
t_expect_fail "an id the spec names but the patch does not" "does not name CVE-2026-11111 in its name or text"
expect_untouched "an id the spec names but the patch does not"
cp "$BP/good.spec" "$T_SERVE/php.spec"
backport --url "$ALMA_URL" --id CVE-2026-129474
t_expect_ok "a good backport"
cmp -s "$BP_TARGET" "$BP/good.patch" || t_fail "a good backport: $BP_TARGET is not the patch"
[ "$(ls -A "$BP_DIR")" = 0001-cve-2026-129474.patch ] || t_fail "a good backport left files: $(ls -A "$BP_DIR")"
[ "$(cat "$T_RELEASE_LOG")" = "lock set php-backport 8.1.34+cve-2026-129474 --url $ALMA_URL --sha256 $GOOD_BP_SHA --size $(ck_size "$BP/good.patch") --license PHP-3.01 --signature none" ] ||
  t_fail "a good backport: lock set was called as '$(cat "$T_RELEASE_LOG")'"
for want in "    main/b.c" "no 0000-security.patch in the stack" "the lock has no php-patches pin for it yet"; do
  case "$T_OUT" in
    *"$want"*) ;;
    *) t_fail "a good backport: the report lacks '$want': $T_OUT" ;;
  esac
done
[ -z "$(find "$T_ROOT" -maxdepth 1 -name 'ck-refresh.*')" ] || t_fail "php-backport: temporary folder left"
t_ok "a good backport is written as 0001-<id>.patch and pinned with its own SHA256, and the report names its files and the missing php-patches pin"
line_info cve-2026-129474 "$GOOD_BP_SHA" >"$T_LINE_INFO"

# php-patches 8.1 with that backport pinned: its id counts as present, and
# it applies again on top of the new security patch.
printf 'CVE-2026-151113 CVE-2026-129474 GHSA-8mjj-2r7p-4hg2\n' >"$BP/ids"
patches_81() {
  : >"$T_RELEASE_LOG"
  PATH="$T_GITBIN:$PATH" T_GIT_HEAD=$HEAD_HEX TMPDIR="$T_ROOT" \
    t_sh "$BP_REFRESH" 'ck_patches_main "$@"' 8.1 --commit "$HEAD_HEX" --ids "$BP/ids"
}
patches_81
t_expect_ok "php-patches with a backport"
case "$T_OUT" in
  *"backported (php-backport pins): CVE-2026-129474 GHSA-8mjj-2r7p-4hg2"*) ;;
  *) t_fail "php-patches with a backport: the report does not list the backported id: $T_OUT" ;;
esac
case "$T_OUT" in
  *"waived"*) t_fail "php-patches with a backport: a backported id is reported as waived" ;;
esac
case "$T_OUT" in
  *"then the line's other patches apply with no fuzz, as the build applies them: 0001-cve-2026-129474.patch"*) ;;
  *) t_fail "php-patches with a backport: the report does not name the backport applied on top: $T_OUT" ;;
esac
grep -q '^lock set php-patches 8.1.34+' "$T_RELEASE_LOG" || t_fail "php-patches with a backport: no php-patches pin: $(cat "$T_RELEASE_LOG")"
cmp -s "$BP_TARGET" "$BP/good.patch" || t_fail "php-patches with a backport: the backport changed"
rm "$BP_DIR/0000-security.patch"
t_ok "php-patches counts a pinned backport's id, and the ids its patch names, as present, apart from NEWS and waivers, and applies it on top of the new security patch"

printf 'CVE-2026-151113 CVE-2026-129474\n' >"$BP/ids"
cp "$BP/a.patch" "$BP_TARGET"
line_info cve-2026-129474 "$(ck_sha256 "$BP/a.patch")" >"$T_LINE_INFO"
patches_81
t_expect_fail "a backport the new tree breaks" "0001-cve-2026-129474.patch does not apply with no fuzz on the php.net tarball plus the new 0000-security.patch"
t_expect_fail "a backport the new tree breaks" "refresh-pins.sh php-backport 8.1 --remove cve-2026-129474"
[ ! -e "$BP_DIR/0000-security.patch" ] || t_fail "a backport the new tree breaks: the security patch was written"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "a backport the new tree breaks: the lock was called: $(cat "$T_RELEASE_LOG")"
cp "$BP/good.patch" "$BP_TARGET"
patches_81
t_expect_fail "a pinned backport with other bytes" "but the lock's php-backport pin records"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "a pinned backport with other bytes: the lock was called"
t_ok "php-patches refuses, with nothing written, a backport that no longer applies on the new tree, and names --remove"

line_info cve-2026-129474 "$GOOD_BP_SHA" >"$T_LINE_INFO"
: >"$T_RELEASE_LOG"
T_LOCK_SET_FAIL=1 backport --remove CVE-2026-129474
t_expect_fail "a remove the lock refuses" "lock remove failed"
cmp -s "$BP_TARGET" "$BP/good.patch" || t_fail "a remove the lock refuses: the patch is not back"
[ "$(ls -A "$BP_DIR")" = 0001-cve-2026-129474.patch ] || t_fail "a refused remove left files: $(ls -A "$BP_DIR")"
: >"$T_RELEASE_LOG"
backport --remove ghsa-8mjj-2r7p-4hg2
t_expect_fail "a remove of an id with no pin" "the lock has no php-backport pin for ghsa-8mjj-2r7p-4hg2"
backport --remove CVE-2026-129474
t_expect_ok "remove a backport"
[ -z "$(ls -A "$BP_DIR")" ] || t_fail "remove a backport left files: $(ls -A "$BP_DIR")"
[ "$(cat "$T_RELEASE_LOG")" = "lock remove php-backport 8.1.34+cve-2026-129474" ] ||
  t_fail "remove a backport: the lock was called as '$(cat "$T_RELEASE_LOG")'"
t_ok "--remove takes the file and the pin out together, and a refused remove puts the file back"

printf '%s\nphp-backport\t8.1.34+cve-2026-129474\t%s\t%s\t1\tPHP-3.01\tnone\t%s\n' \
  "$BP_PIN" "$ALMA_URL" "$GOOD_BP_SHA" "$ALMA_FILE" >"$BP/export"
t_sh "$BP_REFRESH" 'ck_php_backports_stale "$1"' 8.1.35
t_expect_fail "a php pin move under a backport" "run refresh-pins.sh php-backport 8.1 --remove <id> for each"
t_sh "$BP_REFRESH" 'ck_php_backports_stale "$1"' 8.1.34
t_expect_ok "the same php pin again"
t_sh "$BP_REFRESH" 'ck_php_backports_stale "$1"' 8.10.1
t_expect_ok "another line's php pin"
printf '%s\n' "$BP_PIN" >"$BP/export"
unset T_EXPORT T_LINE_INFO
t_ok "a php refresh is refused while the line has backports for the old php release"

# --- php.sh: the patches the build applies ---------------------------------
# php_sh <snippet> [args...]: the snippet with the platform file and php.sh
# loaded too.
php_sh() {
  local snippet=$1
  shift
  t_sh "$FETCH" '. "$1"; . "$2"; shift 2; '"$snippet" \
    "$PHP_DIR/lib/platform-$(ck_os).sh" "$PHP_DIR/php.sh" "$@"
}
PP="$T_ROOT/php-patches"
T_COMMIT_HEX=0123456789abcdef0123456789abcdef01234567
mkdir -p "$PP"
# A removed line that starts with `-- ` reads `--- ` in the hunk.
cat >"$PP/lexer-parser.patch" <<'EOF'
--- a/Zend/zend_language_scanner.l
+++ b/Zend/zend_language_scanner.l
@@ -1,2 +1,2 @@
 a
--- removed comment.re
+b
--- a/ext/json/json_parser.y
+++ b/ext/json/json_parser.y
@@ -1 +1 @@
-x
+y
\ No newline at end of file
EOF
cat >"$PP/added-conf.patch" <<'EOF'
--- /dev/null
+++ b/ext/standard/added.re
@@ -0,0 +1 @@
+re
--- a/configure.ac
+++ b/configure.ac
@@ -1 +1 @@
-1
+2
--- a/ext/x/config.m4
+++ b/ext/x/config.m4
@@ -1 +1 @@
-1
+2
EOF
cat >"$PP/plain.patch" <<'EOF'
--- a/main/main.c
+++ b/main/main.c
@@ -1 +1 @@
-1
+2
EOF
printf -- '--- a/main/main.c\n+++ b/main/main.c\n@@ -1,3 +1,3 @@\n-1\n+2\n' >"$PP/short.patch"

php_sh 'ck_php_patch_paths "$1"' "$PP/lexer-parser.patch"
t_expect_ok "patch paths"
[ "$T_OUT" = $'Zend/zend_language_scanner.l\next/json/json_parser.y' ] ||
  t_fail "patch paths: the headers only, never a removed line: $T_OUT"
php_sh 'ck_php_patch_paths "$1"' "$PP/added-conf.patch"
[ "$T_OUT" = $'configure.ac\next/standard/added.re\next/x/config.m4' ] ||
  t_fail "patch paths: an added file, without /dev/null: $T_OUT"
php_sh 'ck_php_patch_paths "$1"' "$PP/short.patch"
t_expect_fail "a hunk shorter than its header" "is not a unified diff this build can read"
printf 'diff --git a/Zend/old.l b/Zend/zend_language_scanner.l\nrename from Zend/old.l\nrename to Zend/zend_language_scanner.l\n' >"$PP/rename.patch"
cat "$PP/plain.patch" >>"$PP/rename.patch"
php_sh 'ck_php_patch_paths "$1"' "$PP/rename.patch"
t_expect_fail "a git rename the path list would miss" "is not a unified diff this build can read"
printf 'diff --git a/x b/x\nold mode 100644\nnew mode 100755\n' >"$PP/mode.patch"
php_sh 'ck_php_patch_paths "$1"' "$PP/mode.patch"
t_expect_fail "a git mode change" "is not a unified diff this build can read"
t_ok "a patch's paths come from its headers, with hunks skipped by their counts"

for name in 0000-security.patch 0001-cve-2026-129474.patch 0100-fix.patch 0999-fix.patch; do
  php_sh 'ck_php_patch_name_check "$1"' "$PP/$name"
  t_expect_ok "the patch name $name"
done
for name in 0000-a.patch 0001x.patch 00001-x.patch 0100-.patch fix.patch; do
  php_sh 'ck_php_patch_name_check "$1"' "$PP/$name"
  t_expect_fail "the patch name $name" "has a name the build does not apply"
done
t_ok "the build applies only the security patch, pinned backports and 0100- to 0999- build fixes"

regen() { # <patch>
  php_sh 'ck_php_patch_regen "$(ck_php_patch_paths "$1")"' "$1"
  t_expect_ok "regeneration of ${1##*/}"
}
regen "$PP/lexer-parser.patch"
[ "$T_OUT" = $'re2c\nbison' ] || t_fail "a .l lexer and a .y parser: $T_OUT"
regen "$PP/added-conf.patch"
[ "$T_OUT" = $'re2c\nbuildconf' ] || t_fail "an added .re, configure.ac and config.m4: $T_OUT"
regen "$PP/plain.patch"
[ -z "$T_OUT" ] || t_fail "a C change needs no generator: $T_OUT"
t_ok "a .re or .l source needs re2c, .y bison, configure.ac or .m4 buildconf"

mkdir -p "$PP/with" "$PP/without" "$PP/empty"
cp "$PP/plain.patch" "$PP/with/0000-security.patch"
: >"$PP/empty/0000-security.patch"
PLAIN_SHA=$(ck_sha256 "$PP/plain.patch")
security() { # <dir> <commit|none> <sha256|none>
  php_sh 'ck_php_security_patch_check "$1" "$2" "$3"' "$@"
}
security "$PP/with" "$T_COMMIT_HEX" "$PLAIN_SHA"
t_expect_ok "a pinned commit and its patch"
security "$PP/without" none none
t_expect_ok "no pin and no patch"
security "$PP/with" none none
t_expect_fail "a patch with no pin" "the lock has no php-patches pin"
security "$PP/without" "$T_COMMIT_HEX" "$PLAIN_SHA"
t_expect_fail "a pin with no patch" "is missing or empty"
security "$PP/empty" "$T_COMMIT_HEX" "$PLAIN_SHA"
t_expect_fail "a pin with an empty patch" "is missing or empty"
security "$PP/with" "$T_COMMIT_HEX" "$WRONG_SHA"
t_expect_fail "a patch with other bytes than the pin's" "but the lock's php-patches pin records $WRONG_SHA"
security "$PP/with" "$T_COMMIT_HEX" none
t_expect_fail "a pin with no patch SHA256" "with no patch SHA256"
t_ok "the security patch is there exactly when the lock pins its commit, with the pinned SHA256"

mkdir -p "$PP/bp"
cp "$PP/plain.patch" "$PP/bp/0001-cve-2026-129474.patch"
cp "$PP/plain.patch" "$PP/bp/0100-build-fix.patch"
backports() { # <dir> <pins>
  php_sh 'ck_php_backports_check "$1" "$2"' "$@"
}
backports "$PP/bp" "cve-2026-129474 $PLAIN_SHA"
t_expect_ok "a pinned backport and a build fix"
backports "$PP/bp" ''
t_expect_fail "a backport file with no pin" "the lock has no php-backport pin for cve-2026-129474"
backports "$PP/bp" "cve-2026-129474 $WRONG_SHA"
t_expect_fail "a backport with other bytes than the pin's" "but the lock's php-backport pin records $WRONG_SHA"
backports "$PP/bp" "cve-2026-129474 $PLAIN_SHA"$'\n'"ghsa-8mjj-2r7p-4hg2 $PLAIN_SHA"
t_expect_fail "a pin with no backport file" "pins the php-backport ghsa-8mjj-2r7p-4hg2, but"
rm "$PP/bp/0001-cve-2026-129474.patch"
ln -s ../plain.patch "$PP/bp/0001-cve-2026-129474.patch"
backports "$PP/bp" "cve-2026-129474 $PLAIN_SHA"
t_expect_fail "a backport that is a link" "not a regular file"
t_ok "each 0001-<id>.patch is there exactly when the lock pins its backport, a regular file with the pinned SHA256"

generators() { # <Makefile text> <re2c version>
  rm -rf "$PP/src"
  mkdir "$PP/src"
  printf '%s\n' "$1" >"$PP/src/Makefile"
  php_sh 'CK_PHP_RE2C_VERSION=$2 CK_PHP_BISON_VERSION=; ck_php_generators_check "$1"' "$PP/src" "$2"
}
generators 'RE2C = re2c' 're2c 3.1'
t_expect_ok "configure kept re2c"
generators 'RE2C = exit 0;' 're2c 3.1'
t_expect_fail "configure turned re2c off" "configure refused re2c"
generators 'YACC = exit 0;' 're2c 3.1'
t_expect_fail "no RE2C line" "sets no RE2C"
generators 'RE2C = exit 0;' ''
t_expect_ok "no lexer patched: re2c is not needed"
t_ok "a generator the patches need must survive configure"

mkdir -p "$PP/ver/main"
printf '#define PHP_RELEASE_VERSION 34\n#define PHP_VERSION "8.1.34"\n' >"$PP/ver/main/php_version.h"
php_sh 'CK_PHP_VERSION=$2; ck_php_version_check "$1"' "$PP/ver" 8.1.34
t_expect_ok "the patched source keeps the pinned version"
php_sh 'CK_PHP_VERSION=$2; ck_php_version_check "$1"' "$PP/ver" 8.1.33
t_expect_fail "the patched source names another version" "names PHP_VERSION '8.1.34', not 8.1.33"
t_ok "the patches never change PHP_VERSION"

# --- node, postgresql, adminer and Ubuntu package refreshes ---------------

names_case() { # <name> <version> <url> <licence>
  t_sh "$REFRESH" 'ck_refresh_url "$1" "$2"' "$1" "$2"
  t_expect_ok "the URL of $1"
  [ "$T_OUT" = "$3" ] || t_fail "the URL of $1: printed '$T_OUT'"
  t_sh "$REFRESH" 'ck_refresh_license "$1" "$2"' "$1" "$2"
  t_expect_ok "the licence of $1"
  [ "$T_OUT" = "$4" ] || t_fail "the licence of $1: printed '$T_OUT'"
}
UBUNTU_POOL=https://archive.ubuntu.com/ubuntu/pool/main
names_case node 22.24.0 https://nodejs.org/dist/v22.24.0/node-v22.24.0-linux-x64.tar.gz MIT
names_case postgresql 18.7 https://ftp.postgresql.org/pub/source/v18.7/postgresql-18.7.tar.bz2 PostgreSQL
names_case libedit2 3.1-20230828-1build1 \
  "$UBUNTU_POOL/libe/libedit/libedit2_3.1-20230828-1build1_amd64.deb" BSD-3-Clause
names_case libedit-dev 3.1-20230828-1build1 \
  "$UBUNTU_POOL/libe/libedit/libedit-dev_3.1-20230828-1build1_amd64.deb" BSD-3-Clause
names_case libbsd0 0.12.1-1build1.1 "$UBUNTU_POOL/libb/libbsd/libbsd0_0.12.1-1build1.1_amd64.deb" \
  'BSD-3-Clause AND BSD-2-Clause AND ISC AND MIT AND Beerware AND LicenseRef-Public-Domain'
names_case libmd0 1.1.0-2build1.1 "$UBUNTU_POOL/libm/libmd/libmd0_1.1.0-2build1.1_amd64.deb" \
  'BSD-3-Clause AND BSD-2-Clause AND ISC AND Beerware AND LicenseRef-Public-Domain'
names_case adminer 6.3.4 https://github.com/vrana/adminer/releases/download/v6.3.4/adminer-6.3.4.zip \
  'Apache-2.0 OR GPL-2.0-only'
t_sh "$REFRESH" 'ck_unsigned_reason "$@"' "$PHP_DIR/keys/adminer.unsigned" "$PHP_DIR/keys/adminer.gpg"
t_expect_ok "adminer's unsigned note"
t_ok "node, postgresql, adminer and the Ubuntu packages have their upstream URL and licence"

# refresh_run <args...>: the whole refresh-pins.sh with the stubs, the stub
# git and the stub gpgv first on PATH; CI is unset for the child only.
T_GPGBIN="$T_ROOT/gpgbin"
mkdir "$T_GPGBIN"
cat >"$T_GPGBIN/gpgv" <<'GPGV'
#!/usr/bin/env bash
# A gpgv stand-in: a good detached signature by $T_GPG_FPR, on the pinned
# binary node keyring and SHASUMS256.txt only.
keyring='' sig='' file=''
while [ "$#" -gt 0 ]; do
  case "$1" in
    --keyring) keyring=$2; shift 2 ;;
    --homedir | --status-fd) shift 2 ;;
    --) sig=$2; file=$3; break ;;
    *) shift ;;
  esac
done
case "$keyring" in */build/php/keys/node.gpg) ;; *) echo "stub gpgv: keyring $keyring" >&2; exit 90 ;; esac
[ "${sig##*/}" = SHASUMS256.txt.sig ] && [ "${file##*/}" = SHASUMS256.txt ] ||
  { echo "stub gpgv: not the detached SHASUMS256.txt signature" >&2; exit 90; }
printf '[GNUPG:] NEWSIG\n[GNUPG:] VALIDSIG %s 2026-12-09 1796804557 0 4 0 22 8 01 %s\n' \
  "$T_GPG_FPR" "$T_GPG_FPR" >&3
GPGV
chmod 755 "$T_GPGBIN/gpgv"
refresh_run() {
  T_STATUS=0
  T_OUT=$(env -u CI -u GITHUB_ACTIONS PATH="$T_BIN:$T_GITBIN:$T_GPGBIN:$PATH" TMPDIR="$T_ROOT" \
    bash "$REFRESH" "$@" 2>"$T_ROOT/stderr") || T_STATUS=$?
  T_ERR=$(cat "$T_ROOT/stderr")
}

: >"$T_RELEASE_LOG"
calls=$(t_curl_calls)
refresh_run node 22.24
t_expect_fail "a node version without its patch" "a node version is X.Y.Z"
refresh_run node 22.24.0 --url https://github.com/x/node-v22.24.0-linux-x64.tar.gz
t_expect_fail "node with --url" "node takes no --url"
refresh_run postgresql 18.7.1
t_expect_fail "a postgresql version with three numbers" "a postgresql version is X.Y"
[ "$(t_curl_calls)" = "$calls" ] || t_fail "a malformed node or postgresql version: a download ran"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "a malformed node or postgresql version: lock set was called"
t_ok "node takes only X.Y.Z and its own URL, postgresql only X.Y, before any download"

# The signers of the six pinned releases are all on the allow-list.
t_sh "$REFRESH" 'ck_allowlist_load "$1"' "$PHP_DIR/keys/node.fingerprints"
t_expect_ok "node allow-list"
for fpr in 890C08DB8579162FEE0DF9DB8BEAB4DFCF555EF4 C82FA3AE1CBEDC6BE46B9360C43CEC45C17AB93C \
  CC68F5A3106FF448322E48ED27F5E38D5B0A215F 5BE8A3F6C8A5C01D106C0AD820B1A390B168D356; do
  case $'\n'"$T_OUT"$'\n' in
    *$'\n'"$fpr"$'\n'*) ;;
    *) t_fail "node allow-list: $fpr is not on it" ;;
  esac
done
NODE_FILE=node-v22.24.0-linux-x64.tar.gz
NODE_URL=https://nodejs.org/dist/v22.24.0/$NODE_FILE
cp "$T_ROOT/good.tar.gz" "$T_SERVE/$NODE_FILE"
NODE_SHA=$(ck_sha256 "$T_SERVE/$NODE_FILE")
NODE_SIZE=$(ck_size "$T_SERVE/$NODE_FILE")
printf 'signature bytes\n' >"$T_SERVE/SHASUMS256.txt.sig"
printf '%s  node-v22.24.0-darwin-arm64.tar.gz\n%s  %s\n' "$WRONG_SHA" "$NODE_SHA" "$NODE_FILE" \
  >"$T_SERVE/SHASUMS256.txt"
T_GPG_FPR=5BE8A3F6C8A5C01D106C0AD820B1A390B168D356 refresh_run node 22.24.0
t_expect_ok "refresh node"
[ "$(cat "$T_RELEASE_LOG")" = "lock set node 22.24.0 --url $NODE_URL --sha256 $NODE_SHA --size $NODE_SIZE --license MIT --signature gpg" ] ||
  t_fail "refresh node: lock set was called as '$(cat "$T_RELEASE_LOG")'"
case "$T_OUT" in
  *"checked: gpg signature https://nodejs.org/dist/v22.24.0/SHASUMS256.txt.sig by allowed key 5BE8A3F6C8A5C01D106C0AD820B1A390B168D356"*) ;;
  *) t_fail "refresh node: the report does not name the signature and its key" ;;
esac
: >"$T_RELEASE_LOG"
T_GPG_FPR=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA refresh_run node 22.24.0
t_expect_fail "node signed by another key" "no valid signature from a key on the allow-list"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "node signed by another key: lock set was called"
printf '%s  %s\n' "$WRONG_SHA" "$NODE_FILE" >"$T_SERVE/SHASUMS256.txt"
T_GPG_FPR=5BE8A3F6C8A5C01D106C0AD820B1A390B168D356 refresh_run node 22.24.0
t_expect_fail "node with another hash in SHASUMS256.txt" "the signed SHASUMS256.txt gives $WRONG_SHA"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "node with another hash: lock set was called"
t_ok "a node pin needs SHASUMS256.txt signed by an allowed release key, and its hash there"

# PostgreSQL: the release tarball and GitHub's archive of the tag, made from
# the commit the tag names, with the same tree. The stub git gives every
# archive the commit T_GIT_HEAD.
PG="$T_ROOT/pg"
mkdir -p "$PG/release/postgresql-18.7/src" "$PG/tag/postgres-REL_18_7/src"
for tree in "$PG/release/postgresql-18.7" "$PG/tag/postgres-REL_18_7"; do
  printf 'int main(void) { return 0; }\n' >"$tree/src/main.c"
  printf 'PostgreSQL Database Management System\n' >"$tree/COPYRIGHT"
done
PG_FILE=postgresql-18.7.tar.bz2
PG_URL=https://ftp.postgresql.org/pub/source/v18.7/$PG_FILE
tar -cjf "$T_SERVE/$PG_FILE" -C "$PG/release" postgresql-18.7
tar -czf "$T_SERVE/REL_18_7.tar.gz" -C "$PG/tag" postgres-REL_18_7
PG_SHA=$(ck_sha256 "$T_SERVE/$PG_FILE")
PG_SIZE=$(ck_size "$T_SERVE/$PG_FILE")
printf '%s  %s\n' "$PG_SHA" "$PG_FILE" >"$T_SERVE/$PG_FILE.sha256"
PG_TAG=$(printf '%s\trefs/tags/REL_18_7' "$HEAD_HEX")
T_GIT_OUT=$PG_TAG T_GIT_HEAD=$HEAD_HEX refresh_run postgresql 18.7
t_expect_ok "refresh postgresql"
[ "$(cat "$T_RELEASE_LOG")" = "lock set postgresql 18.7 --url $PG_URL --sha256 $PG_SHA --size $PG_SIZE --license PostgreSQL --signature sha256-file" ] ||
  t_fail "refresh postgresql: lock set was called as '$(cat "$T_RELEASE_LOG")'"
case "$T_OUT" in
  *"checked: the tarball holds exactly the tree of GitHub's archive of that tag (2 files)"*) ;;
  *) t_fail "refresh postgresql: the report does not name the tree check" ;;
esac
: >"$T_RELEASE_LOG"
T_GIT_OUT=$(printf '%s\trefs/tags/REL_18_7' "$OTHER_HEX") T_GIT_HEAD=$HEAD_HEX refresh_run postgresql 18.7
t_expect_fail "postgresql from another commit" "but the tag REL_18_7 of https://github.com/postgres/postgres names $OTHER_HEX"
[ ! -s "$T_RELEASE_LOG" ] || t_fail "postgresql from another commit: lock set was called"
printf 'int main(void) { return 1; }\n' >"$PG/tag/postgres-REL_18_7/src/main.c"
printf 'new\n' >"$PG/tag/postgres-REL_18_7/README"
tar -czf "$T_SERVE/REL_18_7.tar.gz" -C "$PG/tag" postgres-REL_18_7
T_GIT_OUT=$PG_TAG T_GIT_HEAD=$HEAD_HEX refresh_run postgresql 18.7
t_expect_fail "postgresql with another tree" "the release tarball is not the tree of REL_18_7"
case "$T_ERR" in
  *"differs from the tag: src/main.c"*"only in the tag: README"* | *"only in the tag: README"*"differs from the tag: src/main.c"*) ;;
  *) t_fail "postgresql with another tree: the error does not name both files" ;;
esac
[ ! -s "$T_RELEASE_LOG" ] || t_fail "postgresql with another tree: lock set was called"
[ -z "$(find "$T_ROOT" -maxdepth 1 -name 'ck-refresh.*')" ] || t_fail "postgresql: temporary folder left"
t_ok "a postgresql pin needs its .sha256, and exactly the tree of the GitHub tag's commit"

printf 'fetch-selftest: %d checks passed\n' "$T_PASSED"
