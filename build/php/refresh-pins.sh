#!/usr/bin/env bash
# Usage: refresh-pins.sh <name> <version> [--url <url>]
#        refresh-pins.sh php-patches <line> (--commit <sha> | --none) --ids <file or URL>...
#        refresh-pins.sh php-patches-head <line>
#        refresh-pins.sh php-backport <line> (--url <commit URL> --id <CVE or GHSA> | --remove <id>)
#
# Records one pin in catalog/sources.lock.json, and only when a person asks
# for it: the build never refreshes pins, and this script refuses to run in
# CI. It downloads the file into a new empty temporary folder, measures its
# size and SHA256, checks every upstream channel the component has (a second
# published hash, a GPG or minisign signature, PostgreSQL's GitHub mirror),
# prints what it checked, and writes the pin with `ck-release lock set`. A check that exists for the
# component and fails, or cannot be fetched, stops the script.
#
# GPG signatures are checked with gpgv in a temporary home against the
# keyring and fingerprint allow-list in build/php/keys/, so the user's own
# keyring is never read or changed. A GPG component whose key is not
# published on an approved host has a tracked keys/<component>.unsigned note
# with the reason instead of a keyring: its signature is skipped with a
# warning, and the pin records only what was checked.
#
# `php-patches` derives the security patch of an end-of-life PHP line from
# Remi Collet's php-src-security (D49), and `php-backport` pins one fix no
# upstream branch carries from AlmaLinux's PHP package; see
# build/php/patches/README.md.
#
# Needs: CK_RELEASE_BIN (the absolute path of ck-release), curl, gpgv, gpg
# (only to de-armour a keyring), jq (only for php), minisign (optional, for
# libsodium); for postgresql and php-patches also git (read-only: ls-remote
# and get-tar-commit-id); for php-patches diff and patch; for php-backport
# curl and patch.

CK_REFRESH_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=lib/common.sh
. "$CK_REFRESH_DIR/lib/common.sh"
# shellcheck source=lib/fetch.sh
. "$CK_REFRESH_DIR/lib/fetch.sh"
# shellcheck source=lib/patches.sh
. "$CK_REFRESH_DIR/lib/patches.sh"

readonly CK_KEYS_DIR="$CK_REFRESH_DIR/keys"
# The lock's own cap, 2 GiB.
readonly CK_REFRESH_MAX_BYTES=2147483648

# The one source of the end-of-life lines' security backports, and the
# official tree its branches start from (both on github.com).
readonly CK_SECURITY_REPO=https://github.com/remicollet/php-src-security
readonly CK_PHP_SRC_REPO=https://github.com/php/php-src
readonly CK_PATCHES_DIR="$CK_REFRESH_DIR/patches"
# A php-backport pin's URL: one file of AlmaLinux's PHP package at one commit.
readonly CK_BACKPORT_URL_PREFIX=https://git.almalinux.org/rpms/php/raw/commit/
# The cap on a downloaded patch, spec or id list.
readonly CK_REFRESH_TEXT_MAX_BYTES=16777216
# Node's release folders, and the GitHub mirror PostgreSQL's tarballs are
# compared with.
readonly CK_NODE_DIST=https://nodejs.org/dist
readonly CK_POSTGRESQL_REPO=https://github.com/postgres/postgres
readonly CK_UBUNTU_POOL=https://archive.ubuntu.com/ubuntu/pool/main

ck_refresh_usage() {
  cat >&2 <<'EOF'
usage: refresh-pins.sh <name> <version> [--url <url>]
       refresh-pins.sh php-patches <line> (--commit <sha> | --none) --ids <file or URL>...
       refresh-pins.sh php-patches-head <line>
       refresh-pins.sh php-backport <line> --url <commit URL> --id <CVE or GHSA>
       refresh-pins.sh php-backport <line> --remove <CVE or GHSA>

names: php openssl icu curl libxml2 sqlite zlib oniguruma libsodium cacert
       pkgconf patchelf nginx mysql libaio valkey mailpit phpmyadmin
       composer phpredis node postgresql libedit2 libedit-dev libbsd0
       libmd0 adminer
--url is required for sqlite and pkgconf, and replaces the known URL for
any other name except node.

node takes X.Y.Z and keeps one pin per major; postgresql takes X.Y.
libedit2, libedit-dev, libbsd0 and libmd0 take the full Ubuntu 24.04
package version, such as 3.1-20230828-1build1.

php-patches: the security patch of an end-of-life line, from the head of
Remi Collet's PHP-<line>-security-backports branch. --commit is that head,
reviewed (never a branch name); --none is a line with no such branch, which
gets no patch and no pin, and is refused while the branch exists. Each --ids
is a file, or an HTTPS URL on an approved host, that names at least one CVE
or GHSA id; every id must be in the result's NEWS or in
build/php/patches/<line>/waived.txt. The pin records the patch's SHA256,
which the build checks before applying it.

php-patches-head: prints the head commit of that branch, or an empty line
when there is none; it writes nothing (release.sh reads it).

php-backport: one security fix that neither php.net nor Remi's branch
carries, from AlmaLinux's PHP package: --url is
https://git.almalinux.org/rpms/php/raw/commit/<40 hex>/SOURCES/<file>.patch,
reviewed, and the package's SPECS/php.spec at that commit must list the file
and name --id. The patch must apply, with no fuzz, on the line's pinned
tarball after 0000-security.patch and the other backports, as the build
applies them. It is written as build/php/patches/<line>/0001-<id>.patch and
pinned as php-backport <php version>+<id>, which the build checks before
applying it. --remove takes the file and the pin out again, once php.net or
Remi ships the fix.
EOF
  exit 2
}

# ck_refresh_url <name> <version>: prints the known upstream URL. These are
# templates read from the upstream release pages; a wrong one fails on the
# download, and --url replaces it.
ck_refresh_url() {
  local name=$1 v=$2 gh=https://github.com
  case "$name" in
    php) echo "https://www.php.net/distributions/php-$v.tar.xz" ;;
    openssl)
      case "$v" in
        1.1.1*) echo "$gh/openssl/openssl/releases/download/OpenSSL_${v//./_}/openssl-$v.tar.gz" ;;
        *) echo "$gh/openssl/openssl/releases/download/openssl-$v/openssl-$v.tar.gz" ;;
      esac
      ;;
    icu)
      # ICU renamed its release tags and source asset in 78.
      if [ "${v%%.*}" -ge 78 ] 2>/dev/null; then
        echo "$gh/unicode-org/icu/releases/download/release-$v/icu4c-$v-sources.tgz"
      else
        echo "$gh/unicode-org/icu/releases/download/release-${v//./-}/icu4c-${v//./_}-src.tgz"
      fi
      ;;
    curl) echo "$gh/curl/curl/releases/download/curl-${v//./_}/curl-$v.tar.xz" ;;
    libxml2) echo "https://download.gnome.org/sources/libxml2/${v%.*}/libxml2-$v.tar.xz" ;;
    zlib) echo "$gh/madler/zlib/releases/download/v$v/zlib-$v.tar.gz" ;;
    oniguruma) echo "$gh/kkos/oniguruma/releases/download/v$v/onig-$v.tar.gz" ;;
    libsodium) echo "$gh/jedisct1/libsodium/releases/download/$v-RELEASE/libsodium-$v.tar.gz" ;;
    cacert) echo "https://curl.se/ca/cacert-$v.pem" ;;
    patchelf) echo "$gh/NixOS/patchelf/releases/download/$v/patchelf-$v.tar.gz" ;;
    nginx) echo "https://nginx.org/download/nginx-$v.tar.gz" ;;
    mysql)
      # The minimal generic build: the dev tool ships the server, the
      # client and mysqladmin, not the test and debug trees.
      echo "https://cdn.mysql.com/Downloads/MySQL-${v%.*.*}/mysql-$v-linux-glibc2.28-x86_64-minimal.tar.xz"
      ;;
    libaio) echo "https://deb.debian.org/debian/pool/main/liba/libaio/libaio1_$v-4_amd64.deb" ;;
    # GitHub's tag archive; build/valkey/build.sh checks its embedded commit.
    valkey) echo "$gh/valkey-io/valkey/archive/refs/tags/$v.tar.gz" ;;
    mailpit) echo "$gh/axllent/mailpit/releases/download/v$v/mailpit-linux-amd64.tar.gz" ;;
    phpmyadmin) echo "https://files.phpmyadmin.net/phpMyAdmin/$v/phpMyAdmin-$v-all-languages.tar.xz" ;;
    composer) echo "$gh/composer/composer/releases/download/$v/composer.phar" ;;
    # The source release: the compiled adminer-<v>.php cannot load its Redis driver.
    adminer) echo "$gh/vrana/adminer/releases/download/v$v/adminer-$v.zip" ;;
    # GitHub's tag archive, like valkey.
    phpredis) echo "$gh/phpredis/phpredis/archive/refs/tags/$v.tar.gz" ;;
    node) echo "$CK_NODE_DIST/v$v/node-v$v-linux-x64.tar.gz" ;;
    postgresql) echo "https://ftp.postgresql.org/pub/source/v$v/postgresql-$v.tar.bz2" ;;
    # Ubuntu 24.04's packages, bundled into the PostgreSQL build.
    libedit2 | libedit-dev) echo "$CK_UBUNTU_POOL/libe/libedit/${name}_${v}_amd64.deb" ;;
    libbsd0) echo "$CK_UBUNTU_POOL/libb/libbsd/libbsd0_${v}_amd64.deb" ;;
    libmd0) echo "$CK_UBUNTU_POOL/libm/libmd/libmd0_${v}_amd64.deb" ;;
    sqlite | pkgconf) ck_die "$name has no known URL; pass --url" ;;
    *) ck_die "unknown component: $name" ;;
  esac
}

# ck_refresh_license <name> <version>: prints the component's SPDX licence.
ck_refresh_license() {
  case "$1" in
    php) echo PHP-3.01 ;;
    openssl)
      case "$2" in
        1.*) echo OpenSSL ;;
        3.*) echo Apache-2.0 ;;
        *) ck_die "no licence known for openssl $2" ;;
      esac
      ;;
    icu) echo Unicode-3.0 ;;
    curl) echo curl ;;
    libxml2) echo MIT ;;
    sqlite) echo blessing ;;
    zlib) echo Zlib ;;
    oniguruma) echo BSD-2-Clause ;;
    libsodium) echo ISC ;;
    cacert) echo MPL-2.0 ;;
    pkgconf) echo ISC ;;
    patchelf) echo GPL-3.0-or-later ;;
    nginx) echo BSD-2-Clause ;;
    mysql) echo GPL-2.0-only ;;
    libaio) echo LGPL-2.1-or-later ;;
    valkey) echo BSD-3-Clause ;;
    mailpit) echo MIT ;;
    phpmyadmin) echo GPL-2.0-only ;;
    composer) echo MIT ;;
    adminer) echo 'Apache-2.0 OR GPL-2.0-only' ;;
    phpredis) echo PHP-3.01 ;;
    node) echo MIT ;;
    postgresql) echo PostgreSQL ;;
    libedit2 | libedit-dev) echo BSD-3-Clause ;;
    # The licences the package's debian/copyright lists.
    libbsd0) echo 'BSD-3-Clause AND BSD-2-Clause AND ISC AND MIT AND Beerware AND LicenseRef-Public-Domain' ;;
    libmd0) echo 'BSD-3-Clause AND BSD-2-Clause AND ISC AND Beerware AND LicenseRef-Public-Domain' ;;
    *) ck_die "unknown component: $1" ;;
  esac
}

# ck_refresh_check_host <url>: dies unless the URL is HTTPS on an approved
# host (the list ck-release enforces for pins), with no user or port.
ck_refresh_check_host() {
  local url=$1 rest host
  case "$url" in
    https://*) rest=${url#https://} ;;
    *) ck_die "not an HTTPS URL: $url" ;;
  esac
  host=${rest%%/*}
  case "$host" in
    www.php.net | github.com | download.gnome.org | www.sqlite.org | curl.se | \
      downloads.php.net | git.almalinux.org | repo.almalinux.org | \
      security.ubuntu.com | archive.ubuntu.com | nginx.org | cdn.mysql.com | \
      dev.mysql.com | repo.mysql.com | deb.debian.org | files.phpmyadmin.net | \
      nodejs.org | ftp.postgresql.org) ;;
    *) ck_die "host not approved for pins: $host ($url)" ;;
  esac
  [ "$rest" != "$host" ] || ck_die "the URL has no path: $url"
}

# ck_sumfile_hash <sum file> <file name>: prints the one SHA256 the checksum
# file gives for <file name>, in lower case. Reads `<hex>` alone,
# `<hex>  <name>`, `<hex> *<name>` and `SHA256 (<name>) = <hex>` lines,
# after any leading blanks. Dies unless exactly one hash matches.
ck_sumfile_hash() {
  local sumfile=$1 want=$2 line hash name found='' count=0 bare=0 ws=$' \t'
  local hex_re='^[0-9A-Fa-f]{64}$'
  while IFS= read -r line || [ -n "$line" ]; do
    line=${line%$'\r'}
    # shellcheck disable=SC2295 # $ws is meant as a character class
    line=${line#"${line%%[!$ws]*}"}
    [ -n "$line" ] || continue
    hash='' name=''
    case "$line" in
      'SHA256 ('*') = '*)
        name=${line#"SHA256 ("}
        name=${name%%") = "*}
        hash=${line##*") = "}
        ;;
      *)
        # shellcheck disable=SC2295 # $ws is meant as a character class
        hash=${line%%[$ws]*}
        if [ "$hash" != "$line" ]; then
          name=${line#"$hash"}
          # shellcheck disable=SC2295 # $ws is meant as a character class
          name=${name#"${name%%[!$ws]*}"}
          name=${name#\*}
        fi
        ;;
    esac
    [[ $hash =~ $hex_re ]] || continue
    if [ -z "$name" ]; then
      bare=$((bare + 1))
      found=$hash
      count=$((count + 1))
    elif [ "$name" = "$want" ]; then
      found=$hash
      count=$((count + 1))
    fi
  done <"$sumfile"
  [ "$bare" -eq 0 ] || [ "$count" -eq 1 ] || ck_die "$sumfile: more than one hash without a file name"
  [ "$count" -gt 0 ] || ck_die "$sumfile: no SHA256 for $want"
  [ "$count" -eq 1 ] || ck_die "$sumfile: $count SHA256 lines for $want; expected one"
  printf '%s\n' "$found" | tr 'A-F' 'a-f'
}

# ck_allowlist_load <file>: prints the allow-list's fingerprints, one per
# line in upper case. A line is a 40-hex-digit fingerprint, spaces allowed
# inside it; `#` starts a comment. Dies on any other line or an empty list.
ck_allowlist_load() {
  local file=$1 line fpr out='' re='^[0-9A-F]{40}$'
  [ -f "$file" ] || ck_die "missing fingerprint allow-list: $file"
  while IFS= read -r line || [ -n "$line" ]; do
    line=${line%%#*}
    fpr=$(printf '%s' "$line" | tr -d ' \t\r' | tr 'a-f' 'A-F')
    [ -n "$fpr" ] || continue
    [[ $fpr =~ $re ]] || ck_die "$file: not a 40-hex-digit fingerprint: $line"
    out="$out$fpr"$'\n'
  done <"$file"
  [ -n "$out" ] || ck_die "$file lists no fingerprint; fill it from the component's upstream key page"
  printf '%s' "$out"
}

# ck_in_list <word> <newline-separated list>: true when the word is a line.
ck_in_list() {
  local nl=$'\n'
  case "$nl$2$nl" in
    *"$nl$1$nl"*) return 0 ;;
  esac
  return 1
}

# ck_gpg_check_status <status file> <allow-list file>: reads gpgv's
# --status-fd output and prints the allowed fingerprint that made a valid
# signature. Per GnuPG's DETAILS, VALIDSIG's first argument is the signing
# (sub)key's fingerprint and its tenth, when present, the primary key's;
# either may be on the allow-list. Dies on BADSIG, ERRSIG, EXPSIG or
# REVKEYSIG, or when no valid signature comes from an allowed key. Also dies
# on PLAINTEXT: a detached signature has no embedded data, so that line means
# the .asc held its own signed message and the download was never covered.
ck_gpg_check_status() {
  local status=$1 allow signer primary line matched=
  allow=$(ck_allowlist_load "$2") || exit 1
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      '[GNUPG:] BADSIG '* | '[GNUPG:] ERRSIG '* | '[GNUPG:] EXPSIG '* | '[GNUPG:] REVKEYSIG '*)
        ck_die "gpgv reported: ${line#\[GNUPG:\] }"
        ;;
      '[GNUPG:] PLAINTEXT '* | '[GNUPG:] PLAINTEXT_LENGTH '*)
        ck_die "the signature file embeds signed data; expected a detached signature"
        ;;
      '[GNUPG:] VALIDSIG '*)
        primary=
        read -r _ _ signer _ _ _ _ _ _ _ _ primary _ <<<"$line"
        signer=$(printf '%s' "$signer" | tr 'a-f' 'A-F')
        primary=$(printf '%s' "$primary" | tr 'a-f' 'A-F')
        if [ -n "$signer" ] && ck_in_list "$signer" "$allow"; then
          matched=$signer
        elif [ -n "$primary" ] && ck_in_list "$primary" "$allow"; then
          matched=$primary
        else
          ck_log "valid signature by a key not on the allow-list: $signer${primary:+ (primary $primary)}"
        fi
        ;;
    esac
  done <"$status"
  [ -n "$matched" ] || ck_die "no valid signature from a key on the allow-list $2"
  printf '%s\n' "$matched"
}

# ck_gpg_verify <component> <signature> <file> <work dir>: checks a detached
# signature with gpgv in a fresh home under <work dir>, against
# keys/<component>.gpg and keys/<component>.fingerprints. Prints the allowed
# fingerprint that signed.
ck_gpg_verify() {
  local component=$1 sig=$2 file=$3 work=$4 keyring home status
  keyring="$CK_KEYS_DIR/$component.gpg"
  [ -f "$keyring" ] || ck_die "missing keyring $keyring; fetch it from the component's upstream key page"
  ck_allowlist_load "$CK_KEYS_DIR/$component.fingerprints" >/dev/null || exit 1
  home="$work/gnupg"
  mkdir -m 700 "$home" || ck_die "cannot create $home"
  # gpgv reads binary keyrings only.
  if LC_ALL=C grep -q -a -- '-----BEGIN PGP PUBLIC KEY BLOCK-----' "$keyring"; then
    ck_require_cmd gpg
    gpg --homedir "$home" --batch --no-autostart --dearmor <"$keyring" >"$work/keyring.gpg" ||
      ck_die "cannot de-armour $keyring"
    keyring="$work/keyring.gpg"
  fi
  status="$work/gpgv.status"
  if ! gpgv --homedir "$home" --keyring "$keyring" --status-fd 3 -- "$sig" "$file" \
    3>"$status" 2>"$work/gpgv.log"; then
    cat "$work/gpgv.log" >&2
    ck_die "gpgv rejected the signature on $(basename -- "$file")"
  fi
  ck_gpg_check_status "$status" "$CK_KEYS_DIR/$component.fingerprints"
}

# ck_unsigned_reason <note> <keyring>: prints the reason a .unsigned note
# gives, its lines without comments joined by spaces. Dies when the note
# gives no reason, or when the component also has a keyring.
ck_unsigned_reason() {
  local note=$1 keyring=$2 line reason=
  [ ! -e "$keyring" ] || ck_die "both $keyring and $note exist; remove one"
  while IFS= read -r line || [ -n "$line" ]; do
    line=${line%%#*}
    line=$(printf '%s' "$line" | tr -s ' \t\r' '  ')
    line=${line# }
    line=${line% }
    [ -n "$line" ] || continue
    reason="${reason:+$reason }$line"
  done <"$note"
  [ -n "$reason" ] || ck_die "$note gives no reason"
  printf '%s\n' "$reason"
}

# ck_php_json_hash <json> <file name>: prints the sha256 that php.net's
# release JSON gives for the file.
ck_php_json_hash() {
  local hash
  hash=$(jq -r --arg f "$2" \
    '[(.source // .[].source // empty)[] | select(.filename == $f) | .sha256] | if length == 1 then .[0] else empty end' \
    "$1") || ck_die "cannot read php.net's release JSON"
  ck_is_sha256 "$hash" || ck_die "php.net's release JSON has no single sha256 for $2"
  printf '%s\n' "$hash"
}

# --- php-patches ----------------------------------------------------------
# The trees below are compared as manifests: one `<path><TAB><hash>` line per
# file, sorted by path in byte order, where a link's hash is `L:<target>`.

# ck_tree_manifest <dir> <out>: writes the manifest of <dir> to <out>, an
# absolute path outside <dir>. Dies on a device, pipe or socket, and on a
# path or link target with a tab, newline or backslash, which a manifest
# line cannot carry.
ck_tree_manifest() {
  local dir=$1 out=$2 tab=$'\t' nl=$'\n' os odd link target
  if [ -L "$dir" ] || [ ! -d "$dir" ]; then
    ck_die "not a folder: $dir"
  fi
  odd=$(cd "$dir" && find . -mindepth 1 \( -name "*$tab*" -o -name "*$nl*" -o -name '*\\*' -o \
    \( ! -type f ! -type d ! -type l \) \) -print) || ck_die "cannot list $dir"
  [ -z "$odd" ] || ck_die "$dir holds paths a manifest cannot carry:$nl$(printf '%s\n' "$odd" | sed -n 1,5p)"
  os=$(ck_os) || exit 1
  (cd "$dir" && find . -type f -print0) >"$out.files" || ck_die "cannot list the files under $dir"
  if [ -s "$out.files" ]; then
    case "$os" in
      linux) (cd "$dir" && xargs -0 sha256sum) <"$out.files" >"$out.sums" ;;
      macos) (cd "$dir" && xargs -0 shasum -a 256) <"$out.files" >"$out.sums" ;;
    esac || ck_die "cannot hash the files under $dir"
  else
    : >"$out.sums"
  fi
  (cd "$dir" && find . -type l -print) >"$out.links" || ck_die "cannot list the links under $dir"
  : >"$out.linkrows"
  while IFS= read -r link; do
    target=$(cd "$dir" && readlink "$link") || ck_die "cannot read the link $dir/$link"
    case "$target" in
      *"$tab"* | *"$nl"* | *\\*) ck_die "a link target a manifest cannot carry: $dir/$link" ;;
    esac
    printf '%s\tL:%s\n' "${link#./}" "$target" >>"$out.linkrows"
  done <"$out.links"
  # A sum line is 64 hex digits, two characters, then ./<path>.
  {
    awk '{ path = substr($0, 67); sub(/^\.\//, "", path); print path "\t" substr($0, 1, 64) }' "$out.sums"
    cat "$out.linkrows"
  } | LC_ALL=C sort -t "$tab" -k1,1 >"$out" || ck_die "cannot write $out"
  rm -f -- "$out.files" "$out.sums" "$out.links" "$out.linkrows"
}

# ck_join_manifests <a> <b>: prints `<path><TAB><hash in a><TAB><hash in b>`
# for every path of either, with `-` where a manifest lacks the path.
ck_join_manifests() {
  LC_ALL=C join -t $'\t' -a 1 -a 2 -e - -o 0,1.2,2.2 "$1" "$2" ||
    ck_die "cannot compare $1 and $2"
}

# ck_patch_changes <tag> <tarball> <branch> <out dir>: from three manifests,
# writes <out dir>/generated, the tarball's paths that are not in the tag
# (makedist's configure, parsers, lexers and PEAR phar), and
# <out dir>/changes, `M`, `A` or `D`, a tab, then each path the branch
# modifies, adds or deletes against the tag. Dies unless the tarball holds
# every file of the tag, byte for byte, and when the branch adds a path the
# tarball generates.
ck_patch_changes() {
  local tag=$1 tarball=$2 branch=$3 out=$4 tab=$'\t' nl=$'\n' bad
  ck_join_manifests "$tag" "$tarball" >"$out/tag-tarball"
  bad=$(awk -F "$tab" '
    $3 == "-" { print "  only in the tag: " $1 }
    $2 != "-" && $3 != "-" && $2 != $3 { print "  differs from the tag: " $1 }
  ' "$out/tag-tarball") || ck_die "cannot read $out/tag-tarball"
  [ -z "$bad" ] || ck_die "the php.net tarball is not the tag's tree plus generated files:$nl$(printf '%s\n' "$bad" | sed -n 1,20p)"
  awk -F "$tab" '$2 == "-" { print $1 }' "$out/tag-tarball" >"$out/generated" ||
    ck_die "cannot write $out/generated"
  ck_join_manifests "$tag" "$branch" | awk -F "$tab" '
    $2 == "-" { print "A" FS $1; next }
    $3 == "-" { print "D" FS $1; next }
    $2 != $3 { print "M" FS $1 }
  ' >"$out/changes" || ck_die "cannot write $out/changes"
  bad=$(awk -F "$tab" 'FILENAME == ARGV[1] { generated[$0] = 1; next }
    $1 == "A" && ($2 in generated) { print "  " $2 }' "$out/generated" "$out/changes") ||
    ck_die "cannot read $out/changes"
  [ -z "$bad" ] || ck_die "the branch adds files the php.net tarball generates:$nl$bad"
}

# ck_has_nul <file>: true when the file holds a NUL byte, which a text
# patch cannot carry.
ck_has_nul() {
  local size kept
  size=$(ck_size "$1") || exit 1
  kept=$(tr -d '\000' <"$1" | wc -c) || ck_die "cannot read $1"
  kept=$(printf '%s' "$kept" | tr -d ' \t')
  [ "$kept" != "$size" ]
}

# ck_patch_write <tarball dir> <branch dir> <changes> <patch> <excluded>:
# writes one unified diff per change, in the changes' path order, with
# fixed labels and no time stamps, so the same trees give the same bytes.
# A file the diff cannot carry (a NUL byte, or an empty file added or
# deleted) is listed in <excluded> when it sits under a tests folder, which
# the build never compiles or installs, and dies otherwise. So does a change
# to a link.
ck_patch_write() {
  local from=$1 to=$2 changes=$3 patch=$4 excluded=$5 tab=$'\t' kind path a b rc carried
  local old new
  : >"$patch"
  : >"$excluded"
  while IFS="$tab" read -r kind path; do
    a="$from/$path"
    b="$to/$path"
    if [ -L "$a" ] || [ -L "$b" ]; then
      ck_die "the branch changes the link $path, which a patch cannot carry"
    fi
    carried=1
    case "$kind" in
      M) if ck_has_nul "$a" || ck_has_nul "$b"; then carried=0; fi ;;
      A) if [ ! -s "$b" ] || ck_has_nul "$b"; then carried=0; fi ;;
      D) if [ ! -s "$a" ] || ck_has_nul "$a"; then carried=0; fi ;;
      *) ck_die "bad change line: $kind $path" ;;
    esac
    if [ "$carried" -eq 0 ]; then
      case "/$path" in
        */tests/*)
          printf '%s\n' "$path" >>"$excluded"
          continue
          ;;
      esac
      ck_die "the branch changes $path, which a text patch cannot carry (a NUL byte, or an empty file added or deleted)"
    fi
    case "$kind" in
      M) old=a/$path new=b/$path ;;
      A) old=/dev/null new=b/$path a=/dev/null ;;
      D) old=a/$path new=/dev/null b=/dev/null ;;
    esac
    rc=0
    LC_ALL=C diff -a -u --label "$old" --label "$new" -- "$a" "$b" >>"$patch" || rc=$?
    [ "$rc" -eq 1 ] || ck_die "diff found no change, or failed, on $path (exit $rc)"
  done <"$changes"
}

# ck_patch_apply <dir> <patch>: applies the patch to <dir> exactly as the
# build's ck_php_apply_patches does.
ck_patch_apply() {
  (cd "$1" && patch -p1 -N -t -F 0 -i "$2") >&2 ||
    ck_die "the patch does not apply to the php.net tarball with no fuzz"
}

# ck_patch_tree_check <applied> <branch> <generated> <excluded>: dies unless
# the patched tarball's manifest equals the branch's, apart from the
# generated paths (only in the tarball) and the excluded ones.
ck_patch_tree_check() {
  local tab=$'\t' nl=$'\n' bad
  bad=$(ck_join_manifests "$1" "$2" | awk -F "$tab" '
    FILENAME == ARGV[1] { generated[$0] = 1; next }
    FILENAME == ARGV[2] { excluded[$0] = 1; next }
    $2 != "-" && $3 != "-" { if ($2 != $3 && !($1 in excluded)) print "  differs from the branch: " $1; next }
    $3 == "-" { if (!($1 in generated) && !($1 in excluded)) print "  only in the patched tarball: " $1; next }
    !($1 in excluded) { print "  missing from the patched tarball: " $1 }
  ' "$3" "$4" -) || ck_die "cannot compare the patched tarball with the branch"
  [ -z "$bad" ] || ck_die "the php.net tarball plus the patch is not the branch tree:$nl$(printf '%s\n' "$bad" | sed -n 1,20p)"
}

# ck_patch_derive <tag> <tarball> <branch> <work>: the three trees in, and
# in the empty folder <work>: patch, changes, generated, excluded, and
# applied, a copy of the tarball with the patch applied and checked against
# the branch.
ck_patch_derive() {
  local tag=$1 tarball=$2 branch=$3 work=$4
  ck_tree_manifest "$tag" "$work/m-tag"
  ck_tree_manifest "$tarball" "$work/m-tarball"
  ck_tree_manifest "$branch" "$work/m-branch"
  ck_patch_changes "$work/m-tag" "$work/m-tarball" "$work/m-branch" "$work"
  [ -s "$work/changes" ] || ck_die "the branch is the tag's tree: there is no backport to pin; this line takes --none"
  ck_patch_write "$tarball" "$branch" "$work/changes" "$work/patch" "$work/excluded"
  [ -s "$work/patch" ] || ck_die "no change of the branch can be carried by a text patch"
  cp -pR -- "$tarball" "$work/applied" || ck_die "cannot copy the tarball tree"
  ck_patch_apply "$work/applied" "$work/patch"
  ck_tree_manifest "$work/applied" "$work/m-applied"
  ck_patch_tree_check "$work/m-applied" "$work/m-branch" "$work/generated" "$work/excluded"
}

# ck_id_canonical <word>: prints the word as a canonical CVE (upper case) or
# GHSA (`GHSA-` and lower case) id; prints nothing when it is not exactly one.
ck_id_canonical() {
  local word=$1
  local cve_re='^[Cc][Vv][Ee]-[0-9]{4}-[0-9]{4,}$'
  local ghsa_re='^[Gg][Hh][Ss][Aa](-[23456789CFGHJMPQRVWXcfghjmpqrvwx]{4}){3}$'
  if [[ $word =~ $cve_re ]]; then
    printf '%s\n' "$word" | LC_ALL=C tr '[:lower:]' '[:upper:]'
  elif [[ $word =~ $ghsa_re ]]; then
    printf 'GHSA%s\n' "$(printf '%s' "${word:4}" | LC_ALL=C tr '[:upper:]' '[:lower:]')"
  fi
}

# ck_ids_extract <file...>: prints every CVE and GHSA id the files mention,
# canonical, sorted and unique.
ck_ids_extract() {
  local file
  for file in "$@"; do
    [ -f "$file" ] || ck_die "not a file: $file"
  done
  { grep -ohiE 'CVE-[0-9]{4}-[0-9]{4,}|GHSA(-[23456789cfghjmpqrvwx]{4}){3}' -- "$@" || [ "$?" -eq 1 ]; } |
    awk '{ if (toupper(substr($0, 1, 3)) == "CVE") print toupper($0); else print "GHSA" tolower(substr($0, 5)) }' |
    LC_ALL=C sort -u
}

# ck_waivers_load <waived.txt>: prints the ids the file waives, canonical
# and sorted. A line is `<id> <reason>`; `#` starts a comment. Dies on a
# word that is not an id, or an id without a reason. No file waives nothing.
ck_waivers_load() {
  local file=$1 line id reason canonical out=''
  [ -e "$file" ] || [ -L "$file" ] || return 0
  if [ -L "$file" ] || [ ! -f "$file" ]; then
    ck_die "not a regular file: $file"
  fi
  while IFS= read -r line || [ -n "$line" ]; do
    line=${line%%#*}
    line=${line%$'\r'}
    id='' reason=''
    read -r id reason <<<"$line" || true
    [ -n "$id" ] || continue
    canonical=$(ck_id_canonical "$id")
    [ -n "$canonical" ] || ck_die "$file: not a CVE or GHSA id: $id"
    [ -n "$reason" ] || ck_die "$file: $id has no reason; a waiver is the owner's, with the reason beside it"
    out="$out$canonical"$'\n'
  done <"$file"
  [ -z "$out" ] || printf '%s' "$out" | LC_ALL=C sort -u
}

# ck_ids_check <news ids> <source ids> <waived ids> <waived.txt>
# [<backported ids>]: prints the comparison, and dies when a source lists an
# id that is not in NEWS, not declared by one of the line's php-backport
# pins, and not waived. Each file is canonical ids, sorted.
ck_ids_check() {
  local news=$1 sources=$2 waived=$3 file=$4 backported=${5:-/dev/null} nl=$'\n'
  local missing used ported stale redundant
  missing=$(LC_ALL=C comm -23 "$sources" "$news" | LC_ALL=C comm -23 - "$backported" |
    LC_ALL=C comm -23 - "$waived") || ck_die "cannot compare the ids"
  ported=$(LC_ALL=C comm -23 "$sources" "$news" | LC_ALL=C comm -12 - "$backported") ||
    ck_die "cannot compare the ids"
  used=$(LC_ALL=C comm -23 "$sources" "$news" | LC_ALL=C comm -23 - "$backported" |
    LC_ALL=C comm -12 - "$waived") || ck_die "cannot compare the ids"
  stale=$(LC_ALL=C comm -12 "$waived" "$news") || ck_die "cannot compare the ids"
  redundant=$(LC_ALL=C comm -12 "$backported" "$news") || ck_die "cannot compare the ids"
  printf '  ids: %s from the cross-checks, %s in NEWS\n' \
    "$(grep -c . "$sources" || true)" "$(grep -c . "$news" || true)"
  if [ -n "$ported" ]; then
    printf '  backported (php-backport pins): %s\n' "$(printf '%s' "$ported" | tr '\n' ' ')"
  fi
  if [ -n "$used" ]; then
    printf '  waived (%s): %s\n' "$file" "$(printf '%s' "$used" | tr '\n' ' ')"
  fi
  if [ -n "$stale" ]; then
    ck_log "WARNING: waived but now in NEWS, so the waiver can go: $(printf '%s' "$stale" | tr '\n' ' ')"
  fi
  if [ -n "$redundant" ]; then
    ck_log "WARNING: pinned as a php-backport but now in NEWS, so the backport can likely go (refresh-pins.sh php-backport <line> --remove <id>): $(printf '%s' "$redundant" | tr '\n' ' ')"
  fi
  [ -z "$missing" ] || ck_die "a cross-check lists ids that NEWS lacks; review them, then fix the commit, pin each with refresh-pins.sh php-backport, or waive each in $file with a reason:$nl$missing"
}

# ck_tar_commit <archive.tar.gz or .tar.bz2>: prints the commit a
# `git archive` tarball (GitHub's, or PostgreSQL's release) was made from.
ck_tar_commit() {
  local commit unzip
  case "$1" in
    *.tar.gz | *.tgz) unzip=gzip ;;
    *.tar.bz2) unzip=bzip2 ;;
    *) ck_die "ck_tar_commit: not a .tar.gz or .tar.bz2: $1" ;;
  esac
  commit=$(git get-tar-commit-id < <("$unzip" -dc -- "$1")) ||
    ck_die "$1 carries no commit id"
  printf '%s\n' "$commit"
}

# ck_ids_source_count <file> <source>: prints how many CVE and GHSA ids the
# copy of --ids <source> names. Dies when it names none: an empty
# cross-check proves nothing.
ck_ids_source_count() {
  local ids n
  ids=$(ck_ids_extract "$1") || exit 1
  n=$(printf '%s' "$ids" | grep -c . || true)
  [ "$n" -gt 0 ] || ck_die "--ids $2 mentions no CVE or GHSA id"
  printf '%s\n' "$n"
}

# ck_security_branch_head <line>: prints the head commit of the line's
# PHP-<line>-security-backports branch, or an empty line when the
# repository has no such branch. Dies when git cannot read the heads, which
# is never taken for "no branch".
ck_security_branch_head() {
  local head
  head=$(GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 \
    git ls-remote --heads "$CK_SECURITY_REPO" "refs/heads/PHP-$1-security-backports") ||
    ck_die "cannot read the branch heads of $CK_SECURITY_REPO"
  printf '%s\n' "${head%%[[:space:]]*}"
}

# ck_git_tag_commit <repository> <tag>: prints the commit the tag names (an
# annotated tag peeled to its commit), from git ls-remote. Dies when git
# cannot read the tags or the tag is not there.
ck_git_tag_commit() {
  local repo=$1 tag=$2 out hash ref plain='' peeled='' commit_re='^[0-9a-f]{40}$' tab=$'\t'
  out=$(GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 \
    git ls-remote --tags "$repo" "refs/tags/$tag" "refs/tags/$tag^{}") ||
    ck_die "cannot read the tags of $repo"
  while IFS="$tab" read -r hash ref; do
    case "$ref" in
      "refs/tags/$tag^{}") peeled=$hash ;;
      "refs/tags/$tag") plain=$hash ;;
    esac
  done <<<"$out"
  hash=${peeled:-$plain}
  [[ $hash =~ $commit_re ]] || ck_die "$repo has no tag $tag"
  printf '%s\n' "$hash"
}

# ck_php_tag_commit <version>: the commit of php-src's tag php-<version>.
ck_php_tag_commit() {
  ck_git_tag_commit "$CK_PHP_SRC_REPO" "php-$1"
}

# ck_patch_install <patch> <dir> <name> <lock set args...>: puts <patch> in
# place as <dir>/<name>, then runs `ck-release lock set` with the args. The
# patch is renamed in first, since a pin cannot be taken back: when
# `lock set` fails, the previous file (or none) is put back, so the patch and
# the pin never disagree.
ck_patch_install() {
  local patch=$1 dir=$2 name=$3 target temp backup=''
  shift 3
  target="$dir/$name"
  mkdir -p -- "$dir" || ck_die "cannot create $dir"
  # Dot names: the build applies only *.patch, and a glob skips them.
  temp=$(mktemp "$dir/.$name.new.XXXXXX") || ck_die "cannot create a temporary file in $dir"
  if ! cp -- "$patch" "$temp" || ! chmod 644 "$temp"; then
    rm -f -- "$temp"
    ck_die "cannot write $temp"
  fi
  if [ -e "$target" ] || [ -L "$target" ]; then
    backup=$(mktemp "$dir/.$name.old.XXXXXX") || {
      rm -f -- "$temp"
      ck_die "cannot create a backup file in $dir"
    }
    if ! cp -p -- "$target" "$backup"; then
      rm -f -- "$temp" "$backup"
      ck_die "cannot back up $target"
    fi
  fi
  if ! mv -f -- "$temp" "$target"; then
    rm -f -- "$temp" ${backup:+"$backup"}
    ck_die "cannot write $target; the pin is unchanged"
  fi
  if ! ck_release lock set "$@"; then
    if [ -n "$backup" ]; then
      mv -f -- "$backup" "$target" ||
        ck_die "ck-release lock set failed, and the previous $target could not be put back from $backup; the build refuses the patch until both agree"
    else
      rm -f -- "$target" ||
        ck_die "ck-release lock set failed, and the new $target could not be removed; the build refuses the patch until both agree"
    fi
    ck_die "ck-release lock set failed; $target is as it was"
  fi
  if [ -n "$backup" ]; then
    rm -f -- "$backup" || ck_log "WARNING: could not remove $backup"
  fi
}

# ck_security_patch_install <patch> <dir> <version> <commit> <url> <sha256> <size>:
# puts <patch> in place as <dir>/0000-security.patch, then pins php-patches
# <version>+<commit> with the patch's SHA256 (ck_patch_install).
ck_security_patch_install() {
  local patch=$1 dir=$2 version=$3 commit=$4 url=$5 sha=$6 size=$7 patch_sha
  patch_sha=$(ck_sha256 "$patch") || exit 1
  ck_patch_install "$patch" "$dir" "$CK_PHP_SECURITY_PATCH" php-patches "$version+$commit" \
    --url "$url" --sha256 "$sha" --size "$size" --license PHP-3.01 --signature none \
    --patch-sha256 "$patch_sha"
}

# ck_patch_remove <dir> <name> <lock remove args...>: takes <dir>/<name> out
# (when it is there), then runs `ck-release lock remove` with the args. When
# that fails, the file is put back, so the patch and the pin never disagree.
ck_patch_remove() {
  local dir=$1 name=$2 target backup=''
  shift 2
  target="$dir/$name"
  if [ -e "$target" ] || [ -L "$target" ]; then
    backup=$(mktemp "$dir/.$name.old.XXXXXX") || ck_die "cannot create a backup file in $dir"
    mv -f -- "$target" "$backup" || {
      rm -f -- "$backup"
      ck_die "cannot move $target aside; the pin is unchanged"
    }
  fi
  if ! ck_release lock remove "$@"; then
    if [ -n "$backup" ]; then
      mv -f -- "$backup" "$target" ||
        ck_die "ck-release lock remove failed, and $target could not be put back from $backup; the build refuses the line until both agree"
    fi
    ck_die "ck-release lock remove failed; $target is as it was"
  fi
  if [ -n "$backup" ]; then
    rm -f -- "$backup" || ck_log "WARNING: could not remove $backup"
  fi
}

# ck_line_value <lock line output> <key>: prints the key's one value; dies
# when it is absent.
ck_line_value() {
  local value
  value=$(awk -F '\t' -v key="$2" '$1 == key { print $2; found = 1 } END { exit !found }' <<<"$1") ||
    ck_die "ck-release lock line gives no $2"
  printf '%s\n' "$value"
}

# ck_line_backports <lock line output>: prints the line's php-backport pins,
# `<id> <sha256>` each, as lib/patches.sh reads them.
ck_line_backports() {
  awk -F '\t' '$1 == "backport" { print $2 }' <<<"$1"
}

# ck_backport_id <word>: prints a CVE or GHSA id in the lower case of a
# php-backport pin and its file name; dies on anything else.
ck_backport_id() {
  local canonical
  canonical=$(ck_id_canonical "$1")
  [ -n "$canonical" ] || ck_die "not a CVE or GHSA id: $1"
  printf '%s\n' "$canonical" | LC_ALL=C tr '[:upper:]' '[:lower:]'
}

# ck_stack_stage <dir> <out> <skip>: copies every *.patch of the line's
# patches folder <dir> into the empty folder <out>, except the names in
# <skip> (newline-separated), for ck_stack_apply. Run the lib/patches.sh
# checks on <dir> first; a build fix must be a regular file too.
ck_stack_stage() {
  local dir=$1 out=$2 skip=$3 file name
  mkdir "$out" || ck_die "cannot create $out"
  for file in "$dir"/*.patch; do
    if [ ! -e "$file" ] && [ ! -L "$file" ]; then continue; fi
    name=${file##*/}
    if ck_in_list "$name" "$skip"; then continue; fi
    ck_php_patch_name_check "$file"
    if [ -L "$file" ] || [ ! -f "$file" ]; then
      ck_die "not a regular file: $file"
    fi
    cp -- "$file" "$out/$name" || ck_die "cannot copy $file"
  done
}

# ck_stack_apply <tree> <stack> <line> <base>: applies every *.patch in the
# folder <stack> to <tree>, in byte order of their names (the build's C
# locale), exactly as the build does. <base> says what <tree> already is,
# for the messages. Prints the names applied, one per line. Dies naming the
# patch that does not apply.
ck_stack_apply() {
  local tree=$1 stack=$2 line=$3 base=$4 file name id names='' on
  for file in "$stack"/*.patch; do
    if [ -f "$file" ]; then names="$names${file##*/}"$'\n'; fi
  done
  names=$(printf '%s' "$names" | LC_ALL=C sort) || ck_die "cannot sort the patches"
  on=$base
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    if ! (cd "$tree" && patch -p1 -N -t -F 0 -i "$stack/$name") >&2; then
      case "$name" in
        "$CK_PHP_BACKPORT_PREFIX"*.patch)
          id=${name#"$CK_PHP_BACKPORT_PREFIX"}
          id=${id%.patch}
          ck_die "$name does not apply with no fuzz on $on; nothing was changed. If it is pinned already, php.net or Remi may now carry the fix: check, then run refresh-pins.sh php-backport $line --remove $id"
          ;;
      esac
      ck_die "$name does not apply with no fuzz on $on; nothing was changed"
    fi
    on="$on, then $name"
    printf '%s\n' "$name"
  done <<<"$names"
}

# ck_patches_main <line> (--commit <sha> | --none) --ids <file or URL>...
ck_patches_main() {
  [ "$#" -ge 1 ] || ck_refresh_usage
  local line=$1 commit='' none=0 nsources=0 tab=$'\t'
  local sources=() checked=()
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --commit)
        [ "$#" -ge 2 ] || ck_refresh_usage
        commit=$2
        shift 2
        ;;
      --none)
        none=1
        shift
        ;;
      --ids)
        [ "$#" -ge 2 ] || ck_refresh_usage
        sources+=("$2")
        nsources=$((nsources + 1))
        shift 2
        ;;
      *) ck_refresh_usage ;;
    esac
  done
  local line_re='^[0-9]{1,4}\.[0-9]{1,4}$' commit_re='^[0-9a-f]{40}$'
  [[ $line =~ $line_re ]] || ck_die "not a PHP line such as 8.1: $line"
  if [ "$none" -eq 1 ]; then
    [ -z "$commit" ] || ck_die "--commit and --none exclude each other"
  else
    [[ $commit =~ $commit_re ]] ||
      ck_die "--commit takes the reviewed head commit, 40 lower-case hex digits (never a branch name)"
  fi
  [ "$nsources" -gt 0 ] || ck_die "--ids is required: a file, or an HTTPS URL on an approved host, listing the CVE and GHSA ids to cross-check"
  local cmd
  for cmd in curl git diff patch gzip; do
    ck_require_cmd "$cmd"
  done
  ck_release lock check >/dev/null || ck_die "the lock or manifest does not pass ck-release lock check"

  # The branch decides the mode: --none only while Remi has no branch.
  local branch="PHP-$line-security-backports" head
  head=$(ck_security_branch_head "$line") || exit 1
  if [ "$none" -eq 1 ]; then
    [ -z "$head" ] ||
      ck_die "$CK_SECURITY_REPO has the branch $branch (head $head): set \"branch\": \"$branch\" for $line in catalog/php-lines.json, then pass --commit with the reviewed head"
    checked+=("$CK_SECURITY_REPO has no branch $branch")
  else
    [ -n "$head" ] || ck_die "$CK_SECURITY_REPO has no branch $branch; a line without one takes --none"
    [ "$head" = "$commit" ] || ck_die "the head of $branch is $head, not $commit: review the head, then pass it"
    checked+=("$commit is the head of $CK_SECURITY_REPO $branch")
  fi

  local work
  work=$(mktemp -d "${TMPDIR:-/tmp}/ck-refresh.XXXXXX") || ck_die "cannot create a temporary folder"
  work=$(cd "$work" && pwd -P) || ck_die "cannot resolve the temporary folder"
  # Expand now: the path is fixed.
  # shellcheck disable=SC2064
  trap "rm -rf -- '$work'" EXIT

  # The tarball the lock pins for the line, checked against that pin.
  local pin version url sha size file archive
  ck_pins_load --line "$line"
  pin=$(ck_pin php) || exit 1
  IFS="$tab" read -r _ version url sha size _ _ file <<<"$pin"
  CK_CACHE_DIR=${CK_CACHE_DIR:-$work/cache}
  export CK_CACHE_DIR
  archive=$(ck_fetch php "$version" "$url" "$sha" "$size" "$file") || exit 1
  ck_unpack "$archive" "$work/tarball"
  checked+=("php $version: the tarball the lock pins ($url, sha256 $sha)")

  # The line's php-backport pins: checked as the build checks them, their
  # ids (and the ids their patches name) counted as present, and their files applied again on the new tree.
  local dir="$CK_PATCHES_DIR/$line" info pins bid
  info=$(ck_release lock line "$line" --without-patches-pin) || ck_die "ck-release lock line $line failed"
  [ "$(ck_line_value "$info" php)" = "$version" ] || ck_die "ck-release lock line $line names another php version than $version"
  pins=$(ck_line_backports "$info")
  ck_php_backports_check "$dir" "$pins"
  : >"$work/backport-ids.all"
  while read -r bid _; do
    [ -n "$bid" ] || continue
    ck_id_canonical "$bid" >>"$work/backport-ids.all"
    # An advisory has a CVE and a GHSA id, and a patch often names only one
    # of them. The ids the pinned patch itself names count as backported too.
    ck_ids_extract "$dir/$CK_PHP_BACKPORT_PREFIX$bid.patch" >>"$work/backport-ids.all"
  done <<<"$pins"
  LC_ALL=C sort -u "$work/backport-ids.all" >"$work/backport-ids" || ck_die "cannot sort the backport ids"

  # The ids to find in NEWS.
  local src i=0 n
  mkdir "$work/ids" || ck_die "cannot create $work/ids"
  for src in "${sources[@]}"; do
    i=$((i + 1))
    case "$src" in
      https://*)
        ck_refresh_check_host "$src"
        ck_download "$src" "$work/ids/$i" "$CK_REFRESH_TEXT_MAX_BYTES"
        ;;
      *)
        if [ -L "$src" ] || [ ! -f "$src" ] || [ ! -r "$src" ]; then
          ck_die "--ids: not a readable regular file: $src"
        fi
        cp -- "$src" "$work/ids/$i" || ck_die "cannot copy $src"
        ;;
    esac
    n=$(ck_ids_source_count "$work/ids/$i" "$src") || exit 1
    checked+=("$n ids from $src")
  done
  ck_ids_extract "$work/ids"/* >"$work/source-ids"

  local news b_url b_file b_sha b_size t_url t_commit tag_commit
  if [ "$none" -eq 1 ]; then
    ck_release lock export >"$work/lock" || ck_die "ck-release lock export failed"
    if awk -F "$tab" -v prefix="$line." '$1 == "php-patches" && index($2, prefix) == 1 { found = 1 } END { exit !found }' "$work/lock"; then
      ck_die "the lock pins php-patches for $line; a line with no branch has none"
    fi
    news="$work/tarball/NEWS"
  else
    b_url="$CK_SECURITY_REPO/archive/$commit.tar.gz"
    b_file="$work/dl-branch/$commit.tar.gz"
    ck_refresh_check_host "$b_url"
    mkdir "$work/dl-branch" "$work/dl-tag" || ck_die "cannot create the download folders"
    ck_log "downloading $b_url"
    ck_download "$b_url" "$b_file" "$CK_REFRESH_MAX_BYTES"
    b_size=$(ck_size "$b_file") || exit 1
    b_sha=$(ck_sha256 "$b_file") || exit 1
    [ "$(ck_tar_commit "$b_file")" = "$commit" ] || ck_die "$b_url was not made from $commit"
    checked+=("the branch archive was made from $commit (size $b_size bytes, sha256 $b_sha)")

    t_url="$CK_PHP_SRC_REPO/archive/refs/tags/php-$version.tar.gz"
    ck_refresh_check_host "$t_url"
    ck_log "downloading $t_url"
    ck_download "$t_url" "$work/dl-tag/php-$version.tar.gz" "$CK_REFRESH_MAX_BYTES"
    t_commit=$(ck_tar_commit "$work/dl-tag/php-$version.tar.gz") || exit 1
    tag_commit=$(ck_php_tag_commit "$version") || exit 1
    [ "$t_commit" = "$tag_commit" ] ||
      ck_die "$t_url was made from $t_commit, but the tag php-$version of $CK_PHP_SRC_REPO names $tag_commit"
    checked+=("the tag archive was made from $t_commit, the commit the tag php-$version names")
    checked+=("the php-$version tag's tree (commit $t_commit) is the tarball without its generated files")

    ck_unpack "$b_file" "$work/branch"
    ck_unpack "$work/dl-tag/php-$version.tar.gz" "$work/tag"
    mkdir "$work/derive" || ck_die "cannot create $work/derive"
    ck_patch_derive "$work/tag" "$work/tarball" "$work/branch" "$work/derive"
    checked+=("the tarball plus the patch, applied as the build applies it, is the branch tree apart from generated files")
    news="$work/derive/applied/NEWS"
  fi

  [ -f "$news" ] || ck_die "no NEWS in the result"
  local waivers="$dir/waived.txt"
  ck_ids_extract "$news" >"$work/news-ids"
  ck_waivers_load "$waivers" >"$work/waived-ids"
  ck_ids_check "$work/news-ids" "$work/source-ids" "$work/waived-ids" "$waivers" \
    "$work/backport-ids" >"$work/ids-report"

  # The rest of the line's patches, on the result as the build applies them.
  # The tree check above compared the tarball plus the new security patch
  # with the branch before any of them, so a backport never counts as a
  # difference from the branch.
  local tree base applied
  if [ "$none" -eq 1 ]; then
    tree="$work/tarball" base="the php.net tarball"
  else
    tree="$work/derive/applied" base="the php.net tarball plus the new $CK_PHP_SECURITY_PATCH"
  fi
  ck_stack_stage "$dir" "$work/stack" "$CK_PHP_SECURITY_PATCH"
  applied=$(ck_stack_apply "$tree" "$work/stack" "$line" "$base") || exit 1
  if [ -n "$applied" ]; then
    checked+=("then the line's other patches apply with no fuzz, as the build applies them: $(printf '%s' "$applied" | tr '\n' ' ')")
  fi

  local target="$dir/$CK_PHP_SECURITY_PATCH" item
  if [ "$none" -eq 1 ]; then
    if [ -e "$target" ] || [ -L "$target" ]; then
      rm -f -- "$target" || ck_die "cannot remove $target"
      ck_log "removed $target: the line has no security branch"
    fi
    printf 'no security patch for php %s (line %s has no branch on %s)\n' "$version" "$line" "$CK_SECURITY_REPO"
  else
    ck_security_patch_install "$work/derive/patch" "$dir" "$version" "$commit" "$b_url" "$b_sha" "$b_size"
    printf 'pinned php-patches %s+%s (PHP-3.01, signature: none)\n' "$version" "$commit"
    printf '  url: %s\n' "$b_url"
    printf '  patch: %s, %s bytes, sha256 %s\n' "$target" "$(ck_size "$target")" "$(ck_sha256 "$target")"
    printf '  version in the branch: %s\n' \
      "$(grep -m 1 '^#define PHP_VERSION ' "$work/branch/main/php_version.h" || echo 'not found')"
    printf '  files (%s):\n' "$(grep -c . "$work/derive/changes" || true)"
    sed 's/^/    /' "$work/derive/changes"
    printf '  sources the build must regenerate (.re, .l, .y, .m4, configure.ac):\n'
    awk -F "$tab" '$2 ~ /\.(re|l|y|m4)$/ || $2 == "configure.ac" || $2 ~ /\/configure\.ac$/ { print "    " $2; found = 1 }
      END { if (!found) print "    none" }' "$work/derive/changes"
    if [ -s "$work/derive/excluded" ]; then
      printf '  not carried (test files a text patch cannot hold):\n'
      sed 's/^/    /' "$work/derive/excluded"
    fi
    printf '  generated files of the tarball, left as they are: %s\n' "$(grep -c . "$work/derive/generated" || true)"
  fi
  cat "$work/ids-report"
  for item in "${checked[@]}"; do
    printf '  checked: %s\n' "$item"
  done
}

# ck_php_backports_stale <php version>: dies when the line of the new php
# pin has php-backport pins for another php version. Each was checked
# against its own tarball only, and the new release may carry the fix, so
# the owner takes them out first; ck-release refuses the pin anyway.
ck_php_backports_stale() {
  local version=$1 exported stale
  exported=$(ck_release lock export) || ck_die "ck-release lock export failed"
  stale=$(awk -F '\t' -v line="${version%.*}." -v keep="$version+" '
    $1 == "php-backport" && index($2, line) == 1 && index($2, keep) != 1 { print $2 }
  ' <<<"$exported") || ck_die "cannot read ck-release lock export"
  [ -z "$stale" ] ||
    ck_die "PHP ${version%.*} has php-backport pins for another php release: $(printf '%s' "$stale" | tr '\n' ' '). php.net's $version may carry those fixes; check, then run refresh-pins.sh php-backport ${version%.*} --remove <id> for each before this refresh"
}

# ck_spec_lists_patch <spec> <file>: true when the spec has a
# `Patch<N>: <file>` line for exactly that file name.
ck_spec_lists_patch() {
  awk -v file="$2" '
    match($0, /^Patch[0-9]+:[ \t]+/) && substr($0, RLENGTH + 1) == file { found = 1 }
    END { exit !found }
  ' "$1"
}

# ck_backport_main <line> (--url <commit URL> --id <CVE or GHSA> | --remove <id>)
ck_backport_main() {
  [ "$#" -ge 1 ] || ck_refresh_usage
  local line=$1 url='' id='' remove='' tab=$'\t'
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --url | --id | --remove)
        [ "$#" -ge 2 ] || ck_refresh_usage
        case "$1" in
          --url) url=$2 ;;
          --id) id=$2 ;;
          --remove) remove=$2 ;;
        esac
        shift 2
        ;;
      *) ck_refresh_usage ;;
    esac
  done
  local line_re='^[0-9]{1,4}\.[0-9]{1,4}$'
  [[ $line =~ $line_re ]] || ck_die "not a PHP line such as 8.4: $line"
  if [ -n "$remove" ]; then
    if [ -n "$url" ] || [ -n "$id" ]; then
      ck_die "--remove takes no --url or --id"
    fi
    id=$remove
  else
    if [ -z "$url" ] || [ -z "$id" ]; then
      ck_die "php-backport takes --url and --id, or --remove"
    fi
  fi
  local lid
  lid=$(ck_backport_id "$id") || exit 1
  local dir="$CK_PATCHES_DIR/$line" name="$CK_PHP_BACKPORT_PREFIX$lid.patch"
  ck_release lock check >/dev/null || ck_die "the lock or manifest does not pass ck-release lock check"

  # What the lock says about the line, also before its php-patches pin exists.
  local info version branch commit security pins
  info=$(ck_release lock line "$line" --without-patches-pin) || ck_die "ck-release lock line $line failed"
  version=$(ck_line_value "$info" php) || exit 1
  branch=$(ck_line_value "$info" backports_branch) || exit 1
  commit=$(ck_line_value "$info" backports_commit) || exit 1
  security=$(ck_line_value "$info" security_patch_sha256) || exit 1
  pins=$(ck_line_backports "$info")

  if [ -n "$remove" ]; then
    [ -n "$(ck_php_backport_pin "$pins" "$lid")" ] ||
      ck_die "the lock has no php-backport pin for $lid on line $line (php $version)"
    ck_patch_remove "$dir" "$name" php-backport "$version+$lid"
    printf 'removed php-backport %s+%s and %s\n' "$version" "$lid" "$dir/$name"
    return 0
  fi

  local commit_re='^https://git\.almalinux\.org/rpms/php/raw/commit/([0-9a-f]{40})/SOURCES/([A-Za-z0-9][A-Za-z0-9._+-]*\.patch)$'
  local alma_commit pfile spec_url
  [[ $url =~ $commit_re ]] ||
    ck_die "--url must be ${CK_BACKPORT_URL_PREFIX}<40 lower-case hex commit>/SOURCES/<file>.patch (a commit, never a branch): $url"
  alma_commit=${BASH_REMATCH[1]}
  pfile=${BASH_REMATCH[2]}
  case "$pfile" in *..*) ck_die "not a safe file name: $pfile" ;; esac
  ck_refresh_check_host "$url"
  spec_url="${url%/SOURCES/*}/SPECS/php.spec"
  local cmd
  for cmd in curl patch; do
    ck_require_cmd "$cmd"
  done

  # The current files must be what the build would accept.
  ck_php_security_patch_check "$dir" "$commit" "$security"
  ck_php_backports_check "$dir" "$pins"

  local work
  work=$(mktemp -d "${TMPDIR:-/tmp}/ck-refresh.XXXXXX") || ck_die "cannot create a temporary folder"
  work=$(cd "$work" && pwd -P) || ck_die "cannot resolve the temporary folder"
  # Expand now: the path is fixed.
  # shellcheck disable=SC2064
  trap "rm -rf -- '$work'" EXIT

  local checked=() patch="$work/dl/$pfile" spec="$work/spec/php.spec" sha size paths canonical spec_ids
  mkdir "$work/dl" "$work/spec" || ck_die "cannot create the download folders"
  ck_log "downloading $url"
  ck_download "$url" "$patch" "$CK_REFRESH_TEXT_MAX_BYTES"
  ck_refresh_check_host "$spec_url"
  ck_log "downloading $spec_url"
  ck_download "$spec_url" "$spec" "$CK_REFRESH_TEXT_MAX_BYTES"
  ck_spec_lists_patch "$spec" "$pfile" ||
    ck_die "$spec_url has no Patch<N>: $pfile line, so this commit's package does not apply the file"
  canonical=$(ck_id_canonical "$lid")
  spec_ids=$(ck_ids_extract "$spec") || exit 1
  ck_in_list "$canonical" "$spec_ids" || ck_die "$spec_url does not name $canonical"
  # The spec names many ids; only the file itself ties this one to the fix.
  if ! printf '%s\n' "$pfile" | grep -qiF -- "$canonical" && ! grep -qiF -- "$canonical" "$patch"; then
    ck_die "$pfile does not name $canonical in its name or text: check that --id and --url belong together"
  fi
  checked+=("the package's SPECS/php.spec at $alma_commit lists $pfile and names $canonical, and the patch names it too")
  paths=$(ck_php_patch_paths "$patch") || exit 1
  [ -n "$paths" ] || ck_die "$pfile changes no file"
  size=$(ck_size "$patch") || exit 1
  sha=$(ck_sha256 "$patch") || exit 1
  checked+=("$pfile is a unified diff the build reads")

  # The line's pinned tarball, checked against that pin, and the whole
  # stack on it as the build applies it, with this file in its place.
  local pin pversion purl psha psize pfilename archive applied
  ck_pins_load --line "$line"
  pin=$(ck_pin php) || exit 1
  IFS="$tab" read -r _ pversion purl psha psize _ _ pfilename <<<"$pin"
  [ "$pversion" = "$version" ] || ck_die "ck-release lock line $line names php $version, the pin is $pversion"
  CK_CACHE_DIR=${CK_CACHE_DIR:-$work/cache}
  export CK_CACHE_DIR
  archive=$(ck_fetch php "$pversion" "$purl" "$psha" "$psize" "$pfilename") || exit 1
  ck_unpack "$archive" "$work/tree"
  checked+=("php $version: the tarball the lock pins ($purl, sha256 $psha)")
  ck_stack_stage "$dir" "$work/stack" "$name"
  cp -- "$patch" "$work/stack/$name" || ck_die "cannot stage $name"
  applied=$(ck_stack_apply "$work/tree" "$work/stack" "$line" "the php.net tarball") || exit 1
  checked+=("the tarball, then $(printf '%s' "$applied" | tr '\n' ' ' | sed 's/ $//') applied with no fuzz, as the build applies them")

  ck_patch_install "$patch" "$dir" "$name" php-backport "$version+$lid" --url "$url" \
    --sha256 "$sha" --size "$size" --license PHP-3.01 --signature none

  local item
  printf 'pinned php-backport %s+%s (PHP-3.01, signature: none)\n' "$version" "$lid"
  printf '  url: %s\n' "$url"
  printf '  commit: %s (git.almalinux.org rpms/php)\n' "$alma_commit"
  printf '  patch: %s, %s bytes, sha256 %s\n' "$dir/$name" "$size" "$sha"
  printf '  files (%s):\n' "$(printf '%s\n' "$paths" | grep -c .)"
  printf '%s\n' "$paths" | sed 's/^/    /'
  if [ "$commit" != none ]; then
    printf '  applied on top of %s (php-patches %s)\n' "$CK_PHP_SECURITY_PATCH" "$commit"
  else
    printf '  no %s in the stack\n' "$CK_PHP_SECURITY_PATCH"
    if [ "$branch" != none ]; then
      printf '  note: PHP %s takes Remi'"'"'s %s, and the lock has no php-patches pin for it yet; refresh-pins.sh php-patches %s applies this backport again on top of its new %s and refuses it when it no longer applies\n' \
        "$line" "$branch" "$line" "$CK_PHP_SECURITY_PATCH"
    fi
  fi
  for item in "${checked[@]}"; do
    printf '  checked: %s\n' "$item"
  done
}

# --- node and postgresql --------------------------------------------------

# ck_postgresql_mirror_check <version> <tarball> <work>: prints the commit
# the release tarball was made from. PostgreSQL signs nothing, so this is
# its second channel: the commit must be the one GitHub's mirror tag
# REL_<X>_<Y> names, GitHub's archive of that tag must be made from it too,
# and both must hold the same tree, file for file and byte for byte.
ck_postgresql_mirror_check() {
  local version=$1 tarball=$2 work=$3 tag commit got t_url t_file diff tab=$'\t' nl=$'\n'
  tag="REL_${version//./_}"
  commit=$(ck_git_tag_commit "$CK_POSTGRESQL_REPO" "$tag") || exit 1
  got=$(ck_tar_commit "$tarball") || exit 1
  [ "$got" = "$commit" ] ||
    ck_die "$(basename -- "$tarball") was made from $got, but the tag $tag of $CK_POSTGRESQL_REPO names $commit"
  t_url="$CK_POSTGRESQL_REPO/archive/refs/tags/$tag.tar.gz"
  ck_refresh_check_host "$t_url"
  mkdir "$work/dl-tag" || ck_die "cannot create $work/dl-tag"
  t_file="$work/dl-tag/$tag.tar.gz"
  ck_log "downloading $t_url"
  ck_download "$t_url" "$t_file" "$CK_REFRESH_MAX_BYTES"
  got=$(ck_tar_commit "$t_file") || exit 1
  [ "$got" = "$commit" ] || ck_die "$t_url was made from $got, but the tag $tag names $commit"
  ck_unpack "$tarball" "$work/tree-release"
  ck_unpack "$t_file" "$work/tree-tag"
  ck_tree_manifest "$work/tree-release" "$work/m-release"
  ck_tree_manifest "$work/tree-tag" "$work/m-tag"
  diff=$(ck_join_manifests "$work/m-release" "$work/m-tag" | awk -F "$tab" '
    $2 == "-" { print "  only in the tag: " $1; next }
    $3 == "-" { print "  only in the release tarball: " $1; next }
    $2 != $3 { print "  differs from the tag: " $1 }
  ') || ck_die "cannot compare the release tarball with the tag"
  [ -z "$diff" ] ||
    ck_die "the release tarball is not the tree of $tag:$nl$(printf '%s\n' "$diff" | sed -n 1,20p)"
  printf '%s\n' "$commit"
}

ck_refresh_main() {
  # A read of the branch, never a pin: release.sh asks it before a release.
  if [ "${1:-}" = php-patches-head ]; then
    [ "$#" -eq 2 ] || ck_refresh_usage
    local line_re='^[0-9]{1,4}\.[0-9]{1,4}$'
    [[ $2 =~ $line_re ]] || ck_die "not a PHP line such as 8.1: $2"
    ck_require_cmd git
    ck_security_branch_head "$2"
    return
  fi
  if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ]; then
    ck_die "refresh-pins.sh does not run in CI: a person refreshes pins and reviews the lock diff"
  fi
  if [ "${1:-}" = php-patches ]; then
    shift
    ck_patches_main "$@"
    return
  fi
  if [ "${1:-}" = php-backport ]; then
    shift
    ck_backport_main "$@"
    return
  fi
  [ "$#" -ge 2 ] || ck_refresh_usage
  local name=$1 version=$2 url='' work file sha size license kind=none
  local checked=() fpr expected
  shift 2
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --url)
        [ "$#" -ge 2 ] || ck_refresh_usage
        url=$2
        shift 2
        ;;
      *) ck_refresh_usage ;;
    esac
  done
  local name_re='^[a-z0-9][a-z0-9-]{0,31}$' version_re='^[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}$'
  [[ $name =~ $name_re ]] || ck_die "not a component name: $name"
  [[ $version =~ $version_re ]] || ck_die "not a version: $version"
  case "$version" in *..*) ck_die "not a version: $version" ;; esac
  # The forms ck-release accepts for these pins, checked before a download.
  local number='(0|[1-9][0-9]{0,3})'
  local node_re="^$number\\.$number\\.$number\$" postgresql_re="^[1-9][0-9]{0,3}\\.$number\$"
  case "$name" in
    node)
      [ -z "$url" ] || ck_die "node takes no --url: its pin is always $CK_NODE_DIST/v<version>/node-v<version>-linux-x64.tar.gz"
      [[ $version =~ $node_re ]] || ck_die "a node version is X.Y.Z, such as 22.24.0: $version"
      ;;
    postgresql)
      [[ $version =~ $postgresql_re ]] || ck_die "a postgresql version is X.Y, such as 18.7: $version"
      ;;
  esac
  license=$(ck_refresh_license "$name" "$version") || exit 1
  if [ -z "$url" ]; then
    url=$(ck_refresh_url "$name" "$version") || exit 1
  fi
  ck_refresh_check_host "$url"
  ck_require_cmd curl
  ck_release lock check >/dev/null || ck_die "the lock or manifest does not pass ck-release lock check"
  if [ "$name" = php ]; then
    ck_php_backports_stale "$version"
  fi

  work=$(mktemp -d "${TMPDIR:-/tmp}/ck-refresh.XXXXXX") || ck_die "cannot create a temporary folder"
  # Expand now: the path is fixed.
  # shellcheck disable=SC2064
  trap "rm -rf -- '$work'" EXIT
  file=${url##*/}
  mkdir "$work/dl" || ck_die "cannot create $work/dl"
  ck_log "downloading $url"
  ck_download "$url" "$work/dl/$file" "$CK_REFRESH_MAX_BYTES"
  size=$(ck_size "$work/dl/$file") || exit 1
  sha=$(ck_sha256 "$work/dl/$file") || exit 1
  checked+=("size $size bytes, sha256 $sha")

  # A second published hash.
  case "$name" in
    php)
      ck_require_cmd jq
      local json_url="https://www.php.net/releases/index.php?json&version=$version"
      ck_download "$json_url" "$work/release.json" 1048576
      expected=$(ck_php_json_hash "$work/release.json" "$file") || exit 1
      [ "$expected" = "$sha" ] || ck_die "php.net's release JSON gives $expected for $file, the download is $sha"
      checked+=("sha256 matches php.net's release JSON")
      ;;
    openssl | oniguruma | cacert | phpmyadmin | postgresql)
      ck_refresh_check_host "$url.sha256"
      ck_download "$url.sha256" "$work/sum" 65536
      expected=$(ck_sumfile_hash "$work/sum" "$file") || exit 1
      [ "$expected" = "$sha" ] || ck_die "$file.sha256 gives $expected, the download is $sha"
      checked+=("sha256 matches $url.sha256")
      kind=sha256-file
      ;;
    libxml2)
      local sum_url="${url%/*}/libxml2-$version.sha256sum"
      ck_refresh_check_host "$sum_url"
      ck_download "$sum_url" "$work/sum" 65536
      expected=$(ck_sumfile_hash "$work/sum" "$file") || exit 1
      [ "$expected" = "$sha" ] || ck_die "${sum_url##*/} gives $expected, the download is $sha"
      checked+=("sha256 matches $sum_url")
      kind=sha256-file
      ;;
    node)
      # The detached .sig covers SHASUMS256.txt byte for byte; the .asc is
      # clearsigned, and gpg's check refuses embedded signed data.
      local sums_url="${url%/*}/SHASUMS256.txt"
      ck_require_cmd gpgv
      ck_refresh_check_host "$sums_url"
      ck_refresh_check_host "$sums_url.sig"
      ck_download "$sums_url" "$work/SHASUMS256.txt" 1048576
      ck_download "$sums_url.sig" "$work/SHASUMS256.txt.sig" 65536
      fpr=$(ck_gpg_verify node "$work/SHASUMS256.txt.sig" "$work/SHASUMS256.txt" "$work") || exit 1
      checked+=("gpg signature $sums_url.sig by allowed key $fpr")
      expected=$(ck_sumfile_hash "$work/SHASUMS256.txt" "$file") || exit 1
      [ "$expected" = "$sha" ] || ck_die "the signed SHASUMS256.txt gives $expected for $file, the download is $sha"
      checked+=("sha256 matches the signed $sums_url")
      kind=gpg
      ;;
  esac

  # A signature.
  case "$name" in
    php | openssl | curl | icu | zlib | phpmyadmin | composer | adminer)
      if [ -f "$CK_KEYS_DIR/$name.unsigned" ]; then
        local reason
        reason=$(ck_unsigned_reason "$CK_KEYS_DIR/$name.unsigned" "$CK_KEYS_DIR/$name.gpg") || exit 1
        ck_log "WARNING: the $name signature was NOT verified: $reason"
        checked+=("no signature check (keys/$name.unsigned: $reason)")
      else
        ck_require_cmd gpgv
        ck_refresh_check_host "$url.asc"
        ck_download "$url.asc" "$work/sig.asc" 1048576
        fpr=$(ck_gpg_verify "$name" "$work/sig.asc" "$work/dl/$file" "$work") || exit 1
        checked+=("gpg signature $url.asc by allowed key $fpr")
        kind=gpg
      fi
      ;;
    libsodium)
      if command -v minisign >/dev/null 2>&1; then
        local pub="$CK_KEYS_DIR/libsodium.minisign.pub"
        [ -f "$pub" ] || ck_die "missing $pub; fetch it from libsodium's documentation"
        ck_refresh_check_host "$url.minisig"
        ck_download "$url.minisig" "$work/sig.minisig" 65536
        minisign -V -p "$pub" -m "$work/dl/$file" -x "$work/sig.minisig" >&2 ||
          ck_die "minisign rejected the signature on $file"
        checked+=("minisign signature $url.minisig against $pub")
        kind=minisig
      else
        ck_log "WARNING: minisign is not installed, so the libsodium signature was NOT verified."
        ck_log "WARNING: the pin is recorded with signature 'none'. Install minisign and run again to verify it."
      fi
      ;;
  esac
  if [ "$name" = postgresql ]; then
    ck_require_cmd git gzip bzip2
    local commit
    commit=$(ck_postgresql_mirror_check "$version" "$work/dl/$file" "$work") || exit 1
    checked+=("the tarball was made from $commit, the commit the tag REL_${version//./_} of $CK_POSTGRESQL_REPO names")
    checked+=("the tarball holds exactly the tree of GitHub's archive of that tag ($(grep -c . "$work/m-release") files)")
  fi
  if [ "$kind" = none ]; then
    ck_log "WARNING: nothing upstream was checked for $name $version besides this download; review the hash by hand"
  fi

  ck_release lock set "$name" "$version" --url "$url" --sha256 "$sha" --size "$size" \
    --license "$license" --signature "$kind" || ck_die "ck-release lock set failed"

  printf 'pinned %s %s (%s, signature: %s)\n' "$name" "$version" "$license" "$kind"
  printf '  url: %s\n' "$url"
  local item
  for item in "${checked[@]}"; do
    printf '  checked: %s\n' "$item"
  done
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  ck_refresh_main "$@"
fi
