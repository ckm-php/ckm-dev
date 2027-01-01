#!/usr/bin/env bash
# Downloads one upstream file for the Windows research spike (windows-spike.yml)
# and checks it before anything unpacks it. Research only, never a release.
#
#   fetch.sh [--env NAME] [--alt URL] <url> <sha256> <size> <dest-dir> [check]...
#
# The gate is the SHA-256 and size pinned in the workflow: a mismatch deletes
# the file and fails. Each check adds the upstream's own evidence; a
# disagreement also fails, evidence that cannot be read is only recorded:
#   sums=<url>         a list of "<sha256> [*]<name>" lines (sha256sum.txt, SHASUMS256.txt)
#   sha256file=<url>   a "<sha256>  <name>" file
#   md5file=<url>      a "<md5>  <name>" file (MD5 is never a pin; recorded and compared)
#   pgp=<asc-url>|<fingerprint>|<key-url>[|<key-url>...]   a detached signature
# --env NAME writes NAME=<the file's native path> to $GITHUB_ENV.
# --alt URL is tried when <url> cannot be downloaded (PHP moves old patches to
# releases/archives/); the same pin gates it.
# The result is appended to $FRAGMENT as Markdown.
set -euo pipefail

native_unix() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -u "$1"; else printf '%s\n' "$1"; fi
}
native_win() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
}

fragment=$(native_unix "${FRAGMENT:?FRAGMENT is not set}")
out() { printf '%s\n' "$@" >>"$fragment"; }
die() {
  out "- **FAIL** download check: $*" ''
  printf '::error::%s\n' "$*" >&2
  rm -f -- "${part:-}"
  exit 1
}

env_name='' alt=''
while [ "$#" -ge 2 ]; do
  case "$1" in
    --env) env_name=$2 ;;
    --alt) alt=$2 ;;
    *) break ;;
  esac
  shift 2
done
[ "$#" -ge 4 ] || die "usage: fetch.sh [--env NAME] [--alt URL] <url> <sha256> <size> <dest-dir> [check]..."
url=$1 pin=${2,,} size=$3 dest=$(native_unix "$4")
shift 4
for u in "$url" ${alt:+"$alt"}; do
  case "$u" in https://*) ;; *) die "not an https URL: $u" ;; esac
done
[[ $pin =~ ^[0-9a-f]{64}$ ]] || die "not a SHA-256 pin: $pin"
[[ $size =~ ^[0-9]+$ ]] || die "not a size: $size"

name=${url##*/}
mkdir -p -- "$dest"
[ -z "$(ls -A -- "$dest")" ] || die "$dest is not empty"
part="$dest/.part"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

get() { # <url> <file> <max-bytes>
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --max-filesize "$3" -o "$2" -- "$1"
}

out "### Download: \`$name\`" '' "- URL: $url"
if ! get "$url" "$part" "$((size + 1))"; then
  [ -n "$alt" ] || die "download failed: $url"
  rm -f -- "$part"
  out "- **NOTE** that URL failed; trying $alt"
  get "$alt" "$part" "$((size + 1))" || die "download failed: $alt"
  url=$alt name=${alt##*/}
fi
got_size=$(wc -c <"$part" | tr -d ' ')
got_sha=$(sha256sum -- "$part" | cut -d' ' -f1)
out "- Size: $got_size bytes; SHA-256 \`$got_sha\`"
[ "$got_size" = "$size" ] || die "size $got_size is not the pinned $size"
[ "$got_sha" = "$pin" ] || die "SHA-256 $got_sha is not the pinned $pin"
out "- **PASS** matches the pinned SHA-256 and size"

# Prints the hash a sum file lists for $name, or nothing.
listed() {
  tr -d '\r' <"$1" | awk -v n="$name" '$2 == n || $2 == "*" n { print tolower($1); exit }'
}

pgp_check() { # <asc-url> <fingerprint> <key-url>...
  local asc=$1 fpr=${2^^} home status valid primary
  shift 2
  home="$tmp/gnupg"
  mkdir -m 700 "$home"
  # No keyboxd or agent: an empty common.conf keeps the classic keyring.
  : >"$home/common.conf"
  get "$asc" "$tmp/sig.asc" 65536 || { out "- **NOTE** signature: $asc could not be downloaded"; return 0; }
  local i=0 key
  for key in "$@"; do
    i=$((i + 1))
    get "$key" "$tmp/key$i.asc" 1048576 || { out "- **NOTE** signature: key $key could not be downloaded"; return 0; }
  done
  status="$tmp/status"
  if command -v gpgv >/dev/null 2>&1 && command -v gpg >/dev/null 2>&1; then
    : >"$tmp/ring.gpg"
    for ((k = 1; k <= i; k++)); do
      gpg --dearmor <"$tmp/key$k.asc" >>"$tmp/ring.gpg"
    done
    gpgv --homedir "$home" --keyring "$tmp/ring.gpg" --status-fd 3 -- "$tmp/sig.asc" "$part" \
      3>"$status" 2>"$tmp/gpg.log" || true
  elif command -v gpg >/dev/null 2>&1; then
    gpg --homedir "$home" --batch --quiet --import "$tmp"/key*.asc 2>>"$tmp/gpg.log" || true
    gpg --homedir "$home" --batch --status-fd 3 --verify -- "$tmp/sig.asc" "$part" \
      3>"$status" 2>>"$tmp/gpg.log" || true
    gpgconf --homedir "$home" --kill all >/dev/null 2>&1 || true
  else
    out "- **NOTE** signature: $asc exists, but no gpg on this runner to check it"
    return 0
  fi
  if grep -qE '^\[GNUPG:\] (BADSIG|ERRSIG|REVKEYSIG)' "$status"; then
    die "the signature $asc does not verify: $(grep -E '^\[GNUPG:\] (BADSIG|ERRSIG|REVKEYSIG)' "$status" | head -1)"
  fi
  valid=$(awk '$2 == "VALIDSIG" { print toupper($3) }' "$status" | head -1)
  primary=$(awk '$2 == "VALIDSIG" { print toupper($12) }' "$status" | head -1)
  if [ -n "$valid" ] && { [ "$valid" = "$fpr" ] || [ "$primary" = "$fpr" ]; }; then
    local note=''
    grep -q '^\[GNUPG:\] EXPKEYSIG' "$status" && note=' (the signing key has expired since; the signature predates it)'
    out "- **PASS** signature $asc verifies with key $fpr$note"
  else
    out "- **NOTE** signature $asc: no valid signature by $fpr; gpg said:" '```text'
    cat "$status" "$tmp/gpg.log" >>"$fragment"
    out '```'
  fi
}

for check in "$@"; do
  kind=${check%%=*} arg=${check#*=}
  case "$kind" in
    sums | sha256file)
      if ! get "$arg" "$tmp/sums" 4194304; then
        out "- **NOTE** upstream $arg could not be downloaded"
        continue
      fi
      want=$(listed "$tmp/sums")
      if [ -z "$want" ] && [ "$kind" = sha256file ]; then
        want=$(tr -d '\r' <"$tmp/sums" | awk 'NR == 1 { print tolower($1) }')
      fi
      if [ -z "$want" ]; then
        out "- **NOTE** upstream $arg does not list $name"
      elif [ "$want" = "$got_sha" ]; then
        out "- **PASS** matches the upstream SHA-256 in $arg"
      else
        die "$arg lists $want, the download is $got_sha"
      fi
      ;;
    md5file)
      if ! get "$arg" "$tmp/md5" 65536; then
        out "- **NOTE** upstream $arg could not be downloaded"
        continue
      fi
      want=$(listed "$tmp/md5")
      got=$(md5sum -- "$part" | cut -d' ' -f1)
      if [ -z "$want" ]; then
        out "- **NOTE** upstream $arg does not list $name"
      elif [ "$want" = "$got" ]; then
        out "- **PASS** matches the upstream MD5 in $arg (MD5 only; never a pin)"
      else
        die "$arg lists MD5 $want, the download is $got"
      fi
      ;;
    pgp)
      IFS='|' read -r -a parts <<<"$arg"
      [ "${#parts[@]}" -ge 3 ] || die "pgp=<asc-url>|<fingerprint>|<key-url>... expected: $arg"
      # Never a gate: a tooling failure is a note; a bad signature still dies.
      pgp_check "${parts[@]}" || out "- **NOTE** the signature check could not run"
      ;;
    none)
      out "- **NOTE** upstream publishes no checksum or signature for this file: $arg"
      ;;
    *) die "unknown check: $check" ;;
  esac
done

mv -- "$part" "$dest/$name"
part=
out ''
if [ -n "$env_name" ]; then
  printf '%s=%s\n' "$env_name" "$(native_win "$dest/$name")" >>"$GITHUB_ENV"
fi
