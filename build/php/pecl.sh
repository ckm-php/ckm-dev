# shellcheck shell=bash
# The out-of-tree extension stage: builds the shared extensions that PHP's
# own source does not hold (today `redis`, from phpredis) against the PHP
# that ck_php_build just installed, and installs each .so into that
# prefix's extension folder, where relocation copies it with PHP's own.
# Sourced by build.sh after php.sh; build.sh runs ck_pecl_build between
# ck_php_build and ck_php_relocate.
#
# Each source is a pin in catalog/sources.lock.json (`lock export --stack`
# lists it), fetched and verified like every other input. A GitHub tag
# archive has no upstream signature, so the commit it was cut from is
# pinned here too and checked before the archive is unpacked.
#
# phpize runs autoconf, which the hermetic PATH may not hold, so the
# autoconf it runs is named by absolute path, for phpize only.
#
# Call the functions as plain commands, never in an `if`, `&&` or `||`.

if [ -n "${CK_PECL_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_PHP_SH_LOADED:-}" ]; then
  echo "ck-build: error: source php.sh before pecl.sh" >&2
  exit 1
fi
CK_PECL_SH_LOADED=1

# What ck_pecl_build built, read by relocate.sh: one line per extension,
# seven tab-separated fields: extension, pin name, version, licence, source
# SHA256, commit, unpacked source folder.
CK_PECL_BUILT=

# The autoconf and autoheader phpize runs, set by ck_pecl_autotools.
CK_PECL_AUTOCONF=
CK_PECL_AUTOHEADER=

# ck_pecl_source <extension>: prints the pin that builds an out-of-tree
# extension, or nothing for one that PHP's own source builds.
ck_pecl_source() {
  case "$1" in
    redis) echo phpredis ;;
  esac
}

# ck_pecl_commit <pin> <version>: prints the commit the pinned tag archive
# was cut from. A new pin needs its commit recorded here in the same change.
ck_pecl_commit() {
  case "$1 $2" in
    # phpredis/phpredis tag 6.4.0.
    'phpredis 6.4.0') echo 94d9f04ef060da8c19d62b9566ac8d62ff7f5a83 ;;
    *) ck_die "pecl: no commit recorded for $1 $2; add it to ck_pecl_commit with the pin" ;;
  esac
}

# ck_pecl_flag <extension>: prints the extension's configure flag.
ck_pecl_flag() {
  case "$1" in
    # Session and JSON support are on by default; igbinary, msgpack and the
    # lzf, zstd and lz4 compressors stay off, so redis.so links libc only.
    redis) echo --enable-redis ;;
    *) ck_die "pecl: no configure flag known for the extension $1" ;;
  esac
}

# ck_pecl_autotools: finds the autoconf and autoheader phpize runs.
ck_pecl_autotools() {
  local os dir dirs
  os=$(ck_os)
  case "$os" in
    # The PHP build workflow installs the autoconf package.
    linux) dirs=/usr/bin ;;
    # Homebrew's; macOS builds are paused (D26) and this path is untested.
    macos) dirs=/opt/homebrew/bin ;;
  esac
  CK_PECL_AUTOCONF=
  CK_PECL_AUTOHEADER=
  for dir in $dirs; do
    if [ -x "$dir/autoconf" ] && [ -x "$dir/autoheader" ]; then
      CK_PECL_AUTOCONF="$dir/autoconf"
      CK_PECL_AUTOHEADER="$dir/autoheader"
      return 0
    fi
  done
  ck_die "pecl: phpize needs autoconf and autoheader in $dirs; install autoconf (on Ubuntu: apt-get install autoconf)"
}

# ck_pecl_build_one <line> <extension> <pin>: fetches, checks, builds and
# installs one extension into the line's prefix.
ck_pecl_build_one() {
  local line=$1 ext=$2 want=$3 os entry name version url sha size license file
  local archive expected commit parent src prefix flag cflags ldflags jobs extdir
  # ck_php_build left the line's pins in CK_PINS; the stack's hold the
  # source. Local, so ck_pin sees them and the caller's CK_PINS is kept.
  # shellcheck disable=SC2034 # read by ck_pin
  local CK_PINS=$CK_PHP_STACK_PINS
  os=$(ck_os)
  ck_require_cmd git gzip
  entry=$(ck_pin "$want") || exit 1
  IFS=$'\t' read -r name version url sha size license _ file <<<"$entry"
  expected=$(ck_pecl_commit "$name" "$version") || exit 1
  archive=$(ck_fetch "$name" "$version" "$url" "$sha" "$size" "$file") || exit 1
  commit=$(git get-tar-commit-id < <(gzip -dc -- "$archive")) ||
    ck_die "pecl: the $name $version archive carries no commit id"
  [ "$commit" = "$expected" ] ||
    ck_die "pecl: the $name $version archive was made from commit $commit, expected $expected"

  # Under the build root, so -ffile-prefix-map keeps the path out of the .so.
  parent="$(ck_php_dir "$line")/pecl"
  src="$parent/$name-$version"
  prefix=$(ck_php_prefix "$line")
  ck_run rm -rf "$src"
  ck_run mkdir -p "$parent"
  ck_unpack "$archive" "$src"
  [ -f "$src/config.m4" ] || ck_die "pecl: no config.m4 in $src"
  [ -f "$src/LICENSE" ] || ck_die "pecl: no LICENSE in $src"
  [ -x "$prefix/bin/phpize" ] || ck_die "pecl: no $prefix/bin/phpize; run ck_php_build $line first"
  [ -x "$prefix/bin/php-config" ] || ck_die "pecl: no $prefix/bin/php-config; run ck_php_build $line first"

  ck_pecl_autotools
  ck_php_run "$src" env PHP_AUTOCONF="$CK_PECL_AUTOCONF" PHP_AUTOHEADER="$CK_PECL_AUTOHEADER" \
    "$prefix/bin/phpize"
  flag=$(ck_pecl_flag "$ext") || exit 1
  # The same compiler flags as the PHP stage.
  cflags=$(ck_php_line_cflags "$line")
  # shellcheck disable=SC2153 # LDFLAGS comes from ck_platform_env
  ldflags=$LDFLAGS
  if [ "$os" = linux ]; then
    ldflags="$ldflags -Wl,--as-needed"
  fi
  jobs=$(ck_jobs)
  # shellcheck disable=SC2153 # CFLAGS comes from ck_platform_env
  ck_php_run "$src" env CFLAGS="$CFLAGS${cflags:+ $cflags}" LDFLAGS="$ldflags" \
    ./configure --with-php-config="$prefix/bin/php-config" "$flag"
  ck_php_run "$src" make -j"$jobs"
  ck_php_run "$src" make install
  extdir=$("$prefix/bin/php-config" --extension-dir) || ck_die "pecl: php-config --extension-dir failed"
  [ -f "$extdir/$ext.so" ] || ck_die "pecl: make install wrote no $extdir/$ext.so"
  CK_PECL_BUILT="$CK_PECL_BUILT$(printf '%s\t' "$ext" "$name" "$version" "$license" "$sha" "$commit")$src"$'\n'
  ck_log "pecl: $ext ($name $version) installed into $extdir"
}

# ck_pecl_build <line>: builds every out-of-tree extension the line's
# default or optional class names. Runs after ck_php_build <line>, in the
# same process.
ck_pecl_build() {
  local line=${1:-} name pin
  local -a names
  if [ -z "$line" ] || [ "$line" != "$CK_PHP_LINE" ]; then
    ck_die "pecl: run ck_php_build $line first"
  fi
  CK_PECL_BUILT=
  read -r -a names <<<"$CK_PHP_DEFAULT $CK_PHP_OPTIONAL"
  for name in ${names[@]+"${names[@]}"}; do
    pin=$(ck_pecl_source "$name")
    if [ -n "$pin" ]; then
      ck_pecl_build_one "$line" "$name" "$pin"
    fi
  done
}
