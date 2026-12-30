# shellcheck shell=bash
# The PHP stage: configure, build and install one PHP line into its prefix,
# $(ck_php_prefix <line>), against the line's library stack. Sourced by
# build.sh after deps/all.sh.
#
# The configure flags come from the line's extension classes in
# catalog/php-lines.json (`ck-release lock line`): builtin is compiled in,
# default and optional are built `=shared` (except the out-of-tree ones,
# which pecl.sh builds after PHP). --disable-all starts from
# nothing, so no extension is built that the manifest does not name, and
# --enable-option-checking=fatal stops on a flag the line's configure does
# not know.
#
# The source is the pinned php.net tarball plus build/php/patches/<line>/
# (patches/README.md, lib/patches.sh). An end-of-life line's security patch
# is there exactly when the lock pins its php-patches commit, and each
# backport exactly when the lock pins its php-backport, with the SHA256 the
# pin records; the generated lexers, parsers and configure a patch's
# sources need are rebuilt with re2c, bison and ./buildconf, never taken
# stale from the tarball.
#
# Call the functions as plain commands, never in an `if`, `&&` or `||`.

if [ -n "${CK_PHP_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_FETCH_SH_LOADED:-}" ] || [ -z "${CK_PLATFORM_SH_LOADED:-}" ]; then
  echo "ck-build: error: source deps/all.sh before php.sh" >&2
  exit 1
fi
CK_PHP_SH_LOADED=1
# shellcheck source=lib/patches.sh
. "$CK_REPO_ROOT/build/php/lib/patches.sh"

# What `lock line` says about the loaded line.
CK_PHP_LINE=
CK_PHP_VERSION=
CK_PHP_RELEASE=
CK_PHP_BUILD=
CK_PHP_STACK=
CK_PHP_LICENSE=
CK_PHP_BUILTIN=
CK_PHP_DEFAULT=
CK_PHP_OPTIONAL=
# The line's security end date and, for an end-of-life line, where its
# backports come from: `none` when the line has no patch source, branch or
# pinned commit. CK_PHP_SECURITY_PATCH_PIN is the SHA256 the php-patches pin
# records for the security patch, `none` without a pin.
CK_PHP_SECURITY_UNTIL=
CK_PHP_PATCH_SOURCE=
CK_PHP_BACKPORTS_REPO=
CK_PHP_BACKPORTS_BRANCH=
CK_PHP_BACKPORTS_COMMIT=
CK_PHP_SECURITY_PATCH_PIN=
# The line's php-backport pins, one `<id> <sha256>` line each.
CK_PHP_BACKPORT_PINS=
# The stack's pins, kept because ck_pins_load replaces CK_PINS.
CK_PHP_STACK_PINS=
# The verified CA bundle in the download cache, and its pin.
CK_PHP_CACERT=
CK_PHP_CACERT_VERSION=
CK_PHP_CACERT_LICENSE=
# The PHP source pin.
CK_PHP_SOURCE_SHA256=
# Patch file names applied to the source, and their SHA256s in the same
# order, space-separated.
CK_PHP_PATCHES=
CK_PHP_PATCH_SHA256S=
# The security patch's SHA256, when the line has one.
# shellcheck disable=SC2034 # read by relocate.sh
CK_PHP_SECURITY_SHA256=
# The first --version line of each generator the patches made the build
# run, empty when it did not run.
CK_PHP_RE2C_VERSION=
CK_PHP_BISON_VERSION=
# shellcheck disable=SC2034 # read by relocate.sh
CK_PHP_AUTOCONF_VERSION=
# macOS: the SDK's usr folder, where iconv.h is.
CK_PHP_ICONV_DIR=
# The configure arguments, built by ck_php_configure_args.
CK_PHP_CONFIGURE=()

# ck_php_run <dir> <argv...>: runs one command in <dir> and dies if it fails.
ck_php_run() {
  local dir=$1
  shift
  (cd "$dir" && ck_run "$@") || ck_die "php: $1 failed in $dir"
}

# ck_php_line_load <line>: reads `ck-release lock line <line>` into the
# CK_PHP_* variables above.
ck_php_line_load() {
  local line=${1:-} info key value
  ck_check_line "$line"
  info=$(ck_release lock line "$line") || ck_die "ck-release lock line $line failed"
  [ -n "$info" ] || ck_die "ck-release lock line $line printed nothing"
  CK_PHP_LINE='' CK_PHP_VERSION='' CK_PHP_RELEASE='' CK_PHP_BUILD='' CK_PHP_STACK=''
  CK_PHP_LICENSE='' CK_PHP_BUILTIN='' CK_PHP_DEFAULT='' CK_PHP_OPTIONAL=''
  CK_PHP_SECURITY_UNTIL='' CK_PHP_PATCH_SOURCE='' CK_PHP_BACKPORTS_REPO=''
  CK_PHP_BACKPORTS_BRANCH='' CK_PHP_BACKPORTS_COMMIT='' CK_PHP_SECURITY_PATCH_PIN=''
  CK_PHP_BACKPORT_PINS=''
  local backport_re='^(cve-[0-9]{4}-[0-9]{4,}|ghsa(-[23456789cfghjmpqrvwx]{4}){3}) [0-9a-f]{64}$'
  while IFS=$'\t' read -r key value; do
    case "$key" in
      line) CK_PHP_LINE=$value ;;
      php) CK_PHP_VERSION=$value ;;
      version) CK_PHP_RELEASE=$value ;;
      build) CK_PHP_BUILD=$value ;;
      stack) CK_PHP_STACK=$value ;;
      license) CK_PHP_LICENSE=$value ;;
      builtin) CK_PHP_BUILTIN=$value ;;
      default) CK_PHP_DEFAULT=$value ;;
      optional) CK_PHP_OPTIONAL=$value ;;
      security_until) CK_PHP_SECURITY_UNTIL=$value ;;
      patch_source) CK_PHP_PATCH_SOURCE=$value ;;
      backports_repo) CK_PHP_BACKPORTS_REPO=$value ;;
      backports_branch) CK_PHP_BACKPORTS_BRANCH=$value ;;
      backports_commit) CK_PHP_BACKPORTS_COMMIT=$value ;;
      security_patch_sha256) CK_PHP_SECURITY_PATCH_PIN=$value ;;
      backport)
        [[ $value =~ $backport_re ]] || ck_die "lock line $line: backport '$value'"
        CK_PHP_BACKPORT_PINS="$CK_PHP_BACKPORT_PINS$value"$'\n'
        ;;
      *) ck_die "lock line $line: unknown key: $key" ;;
    esac
  done <<<"$info"
  [ "$CK_PHP_LINE" = "$line" ] || ck_die "lock line $line: printed line '$CK_PHP_LINE'"
  case "$CK_PHP_VERSION" in
    "$line".*) ;;
    *) ck_die "lock line $line: the php pin $CK_PHP_VERSION is not in the line" ;;
  esac
  [ "$CK_PHP_RELEASE" = "$CK_PHP_VERSION-$CK_PHP_BUILD" ] ||
    ck_die "lock line $line: unexpected version $CK_PHP_RELEASE"
  ck_check_release_version 3 "$CK_PHP_RELEASE" PHP
  ck_check_stack "$CK_PHP_STACK"
  [ -n "$CK_PHP_LICENSE" ] || ck_die "lock line $line: no licence"
  [ -n "$CK_PHP_BUILTIN" ] || ck_die "lock line $line: no built-in extensions"
  [[ $CK_PHP_SECURITY_UNTIL =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] ||
    ck_die "lock line $line: security_until is '$CK_PHP_SECURITY_UNTIL'"
  case "$CK_PHP_PATCH_SOURCE:$CK_PHP_BACKPORTS_REPO" in
    none:none | remi-php-src-security:https://github.com/*) ;;
    *) ck_die "lock line $line: patch source '$CK_PHP_PATCH_SOURCE' from '$CK_PHP_BACKPORTS_REPO'" ;;
  esac
  # ck-release requires the pin whenever the line names its branch.
  case "$CK_PHP_BACKPORTS_BRANCH:$CK_PHP_BACKPORTS_COMMIT" in
    none:none) ;;
    "PHP-$line-security-backports:"*)
      [[ $CK_PHP_BACKPORTS_COMMIT =~ ^[0-9a-f]{40}$ ]] ||
        ck_die "lock line $line: backports commit '$CK_PHP_BACKPORTS_COMMIT'"
      [ "$CK_PHP_PATCH_SOURCE" != none ] || ck_die "lock line $line: a branch with no patch source"
      ;;
    *) ck_die "lock line $line: backports branch '$CK_PHP_BACKPORTS_BRANCH', commit '$CK_PHP_BACKPORTS_COMMIT'" ;;
  esac
  # The patch's SHA256 comes with the pin, and only with it.
  if [ "$CK_PHP_BACKPORTS_COMMIT" = none ]; then
    [ "$CK_PHP_SECURITY_PATCH_PIN" = none ] ||
      ck_die "lock line $line: a security patch SHA256 with no backports commit"
  else
    [[ $CK_PHP_SECURITY_PATCH_PIN =~ ^[0-9a-f]{64}$ ]] ||
      ck_die "lock line $line: security patch SHA256 '$CK_PHP_SECURITY_PATCH_PIN'"
  fi
}

# ck_php_stack_load: loads the line's stack pins, checks the stack was built
# from exactly these pins, and fetches the CA bundle. Needs ck_hermetic_env.
ck_php_stack_load() {
  local os pin name version url sha size license file
  [ "${CK_DEPS_PREFIX:-}" = "$(ck_deps_prefix "$CK_PHP_STACK")" ] ||
    ck_die "php: run ck_hermetic_env $CK_PHP_STACK first"
  os=$(ck_os)
  ck_pins_load --stack "$CK_PHP_STACK"
  CK_PHP_STACK_PINS=$CK_PINS
  while IFS=$'\t' read -r name version _ _ _ _ _ _; do
    case "$name" in
      cacert) continue ;;
      patchelf) [ "$os" = linux ] || continue ;;
    esac
    if ! ck_stack_builds "$name"; then continue; fi
    [ -f "$CK_DEPS_PREFIX/.stamps/$name-$version" ] ||
      ck_die "php: stack $CK_PHP_STACK has no $name $version; run build.sh deps $CK_PHP_STACK first"
  done <<<"$CK_PHP_STACK_PINS"
  pin=$(ck_pin cacert) || exit 1
  IFS=$'\t' read -r name version url sha size license _ file <<<"$pin"
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_CACERT=$(ck_fetch "$name" "$version" "$url" "$sha" "$size" "$file") || exit 1
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_CACERT_VERSION=$version
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_CACERT_LICENSE=$license
}

# ck_php_ext_flag <name> <builtin|shared>: prints the configure flag that
# builds the extension that way, or nothing when the line always builds it
# in. Dies for a name or class it does not know.
ck_php_ext_flag() {
  local name=$1 class=$2 shared='' opt=${1//_/-} major=${CK_PHP_LINE%%.*}
  case "$class" in
    builtin) ;;
    shared) shared=shared ;;
    *) ck_die "php: unknown extension class: $class" ;;
  esac
  case "$name" in
    core | date | hash | lexbor | pcre | random | reflection | spl | standard | uri)
      [ -z "$shared" ] || ck_die "php: $name is always built in"
      ;;
    json)
      [ -z "$shared" ] || ck_die "php: json cannot be shared"
      # json is always built in from 8.0.
      if [ "$major" -lt 8 ]; then echo --enable-json; fi
      ;;
    opcache)
      # 7.4 builds opcache.so whatever the flag says; 8.5 always builds it in
      # and has no flag.
      if [ -n "$shared" ]; then echo --enable-opcache; fi
      ;;
    libxml)
      [ -z "$shared" ] || ck_die "php: libxml cannot be shared"
      echo --with-libxml
      ;;
    iconv)
      if [ -n "$CK_PHP_ICONV_DIR" ]; then
        echo "--with-iconv=${shared:+shared,}$CK_PHP_ICONV_DIR"
      else
        echo "--with-iconv${shared:+=shared}"
      fi
      ;;
    redis)
      # Not in PHP's source: pecl.sh builds it after PHP, so no flag here.
      [ -n "$shared" ] || ck_die "php: redis is built shared only"
      ;;
    mysqli | pdo_mysql)
      [ -n "$shared" ] || ck_die "php: $name is built shared only"
      echo "--with-$opt=shared,mysqlnd"
      ;;
    pgsql | pdo_pgsql)
      # The stack's prefix, so configure runs the stack's pg_config (from
      # libpq.sh) and never searches /usr/bin for the runner's.
      [ -n "$shared" ] || ck_die "php: $name is built shared only"
      [ -x "${CK_DEPS_PREFIX:-}/bin/pg_config" ] ||
        ck_die "php: no pg_config in the stack (${CK_DEPS_PREFIX:-unset}); run build.sh deps first"
      echo "--with-$opt=shared,$CK_DEPS_PREFIX"
      ;;
    curl | openssl | pdo_sqlite | sodium | sqlite3 | zlib)
      echo "--with-$opt${shared:+=shared}"
      ;;
    bcmath | calendar | ctype | dom | exif | fileinfo | filter | ftp | intl | \
      mbstring | mysqlnd | pcntl | pdo | phar | posix | session | shmop | \
      simplexml | soap | sockets | sysvmsg | sysvsem | sysvshm | tokenizer | \
      xml | xmlreader | xmlwriter)
      echo "--enable-$opt${shared:+=shared}"
      ;;
    *) ck_die "php: no configure flag known for the extension $name; add it to ck_php_ext_flag" ;;
  esac
}

# ck_php_line_cflags <line>: prints extra CFLAGS a line needs on today's
# compilers. Only lines that are built get an entry.
ck_php_line_cflags() {
  local os
  os=$(ck_os)
  case "$1" in
    7.4)
      # 7.4 predates C23 and the compilers that made these warnings errors;
      # without the flags configure's own probes also fail silently.
      printf '%s' "-std=gnu17 -Wno-error=implicit-function-declaration"
      printf ' %s' -Wno-error=incompatible-pointer-types -Wno-error=int-conversion
      if [ "$os" = macos ]; then
        printf ' %s' -Wno-error=incompatible-function-pointer-types
      fi
      ;;
  esac
}

# ck_php_configure_args <line>: fills CK_PHP_CONFIGURE.
ck_php_configure_args() {
  local line=$1 prefix null name flag major=${1%%.*}
  local -a names
  prefix=$(ck_php_prefix "$line")
  null=$(ck_platform_null_dir)
  # The ini path and scan folder, read at every start without -n, -c or
  # PHPRC: the app always passes -c or PHPRC, and these sit in the null
  # folder, which no account can create.
  # --disable-rpath: relocation sets every library search path, so PHP adds
  # none of its own.
  CK_PHP_CONFIGURE=(
    --enable-option-checking=fatal
    --prefix="$prefix"
    --with-config-file-path="$null/php"
    --with-config-file-scan-dir="$null/php.d"
    --disable-all
    --enable-cli
    --enable-fpm
    --enable-cgi
    --disable-phpdbg
    --disable-debug
    --disable-rpath
    --with-pcre-jit
  )
  read -r -a names <<<"$CK_PHP_BUILTIN"
  for name in ${names[@]+"${names[@]}"}; do
    flag=$(ck_php_ext_flag "$name" builtin) || exit 1
    if [ -n "$flag" ]; then CK_PHP_CONFIGURE+=("$flag"); fi
  done
  read -r -a names <<<"$CK_PHP_DEFAULT $CK_PHP_OPTIONAL"
  for name in ${names[@]+"${names[@]}"}; do
    flag=$(ck_php_ext_flag "$name" shared) || exit 1
    if [ -n "$flag" ]; then CK_PHP_CONFIGURE+=("$flag"); fi
  done
  if [ "$major" -lt 8 ]; then
    # 7.x uses the system's crypt when it supports every algorithm; these
    # answers force PHP's bundled crypt, so libcrypt.so.1 (missing on Fedora
    # and Arch) is never needed. 8.x bundles it unless told otherwise.
    CK_PHP_CONFIGURE+=(
      ac_cv_crypt_des=no
      ac_cv_crypt_ext_des=no
      ac_cv_crypt_md5=no
      ac_cv_crypt_blowfish=no
      ac_cv_crypt_sha256=no
      ac_cv_crypt_sha512=no
    )
  fi
}

# ck_php_patch_regen <paths>: from newline-separated source paths a patch
# touches, prints what the build must regenerate, one word per line in this
# order: re2c (a lexer source, .re or .l: Zend's scanners are .l files that
# re2c reads), bison (a parser source, .y) and buildconf (configure.ac or
# an .m4 file). The php.net tarball ships the generated files, which the
# patches leave as they are.
ck_php_patch_regen() {
  local path re2c=0 bison=0 conf=0
  while IFS= read -r path; do
    case "$path" in
      *.re | *.l) re2c=1 ;;
      *.y) bison=1 ;;
      configure.ac | */configure.ac | *.m4) conf=1 ;;
    esac
  done <<<"$1"
  if [ "$re2c" -eq 1 ]; then echo re2c; fi
  if [ "$bison" -eq 1 ]; then echo bison; fi
  if [ "$conf" -eq 1 ]; then echo buildconf; fi
}

# ck_php_tool_version <tool>: prints the first line of `<tool> --version`.
ck_php_tool_version() {
  local out
  out=$("$1" --version) || ck_die "php: $1 --version failed"
  out=${out%%$'\n'*}
  [ -n "$out" ] || ck_die "php: $1 --version printed nothing"
  printf '%s\n' "$out"
}

# ck_php_apply_patches <src> <line>: checks the security patch and the
# backports against their pins before anything is applied, then applies
# build/php/patches/<line>/*.patch in name order (0000-security.patch, each
# 0001-<id>.patch, then the build fixes), with no fuzz, and records their
# names and SHA256s. Then it
# prepares what the patches need regenerated: re2c and bison must be on the
# PATH for a lexer or parser source, and configure.ac or an .m4 file reruns
# ./buildconf --force.
ck_php_apply_patches() {
  local src=$1 line=$2 dir="$CK_REPO_ROOT/build/php/patches/$2" patch sha paths='' regen word
  CK_PHP_PATCHES=
  CK_PHP_PATCH_SHA256S=
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_SECURITY_SHA256=
  CK_PHP_RE2C_VERSION=
  CK_PHP_BISON_VERSION=
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_AUTOCONF_VERSION=
  ck_php_security_patch_check "$dir" "$CK_PHP_BACKPORTS_COMMIT" "$CK_PHP_SECURITY_PATCH_PIN"
  ck_php_backports_check "$dir" "$CK_PHP_BACKPORT_PINS"
  for patch in "$dir"/*.patch; do
    [ -e "$patch" ] || continue
    ck_php_patch_name_check "$patch"
    if [ -L "$patch" ] || [ ! -f "$patch" ]; then
      ck_die "php: not a regular file: $patch"
    fi
    sha=$(ck_sha256 "$patch") || exit 1
    paths="$paths$(ck_php_patch_paths "$patch")"$'\n' || exit 1
    ck_php_run "$src" patch -p1 -N -t -F 0 -i "$patch"
    CK_PHP_PATCHES="${CK_PHP_PATCHES:+$CK_PHP_PATCHES }${patch##*/}"
    CK_PHP_PATCH_SHA256S="${CK_PHP_PATCH_SHA256S:+$CK_PHP_PATCH_SHA256S }$sha"
    if [ "${patch##*/}" = "$CK_PHP_SECURITY_PATCH" ]; then
      # shellcheck disable=SC2034 # read by relocate.sh
      CK_PHP_SECURITY_SHA256=$sha
    fi
  done
  regen=$(ck_php_patch_regen "$paths") || exit 1
  while IFS= read -r word; do
    case "$word" in
      re2c)
        command -v re2c >/dev/null 2>&1 ||
          ck_die "php: the patches for $line change a lexer source (.re or .l), so re2c must be on the PATH to regenerate it"
        CK_PHP_RE2C_VERSION=$(ck_php_tool_version re2c) || exit 1
        ck_log "php: regenerating with $CK_PHP_RE2C_VERSION"
        ;;
      bison)
        command -v bison >/dev/null 2>&1 ||
          ck_die "php: the patches for $line change a parser source (.y), so bison must be on the PATH to regenerate it"
        CK_PHP_BISON_VERSION=$(ck_php_tool_version bison) || exit 1
        ck_log "php: regenerating with $CK_PHP_BISON_VERSION"
        ;;
      buildconf)
        command -v autoconf >/dev/null 2>&1 ||
          ck_die "php: the patches for $line change configure.ac or an .m4 file, so autoconf must be on the PATH for ./buildconf"
        # shellcheck disable=SC2034 # read by relocate.sh
        CK_PHP_AUTOCONF_VERSION=$(ck_php_tool_version autoconf) || exit 1
        ck_log "php: regenerating with $CK_PHP_AUTOCONF_VERSION"
        ck_php_run "$src" ./buildconf --force
        ;;
      '') ;;
      *) ck_die "php: unknown regeneration step: $word" ;;
    esac
  done <<<"$regen"
}

# ck_php_generators_check <src>: after configure, dies when configure turned
# off a generator the patches need. PHP's configure sets RE2C or YACC to
# `exit 0;` when the tool is missing or too old and the tarball ships the
# generated file, so make would build the old lexer or parser silently.
ck_php_generators_check() {
  local src=$1 var tool version
  [ -f "$src/Makefile" ] || ck_die "php: configure wrote no Makefile in $src"
  for var in RE2C YACC; do
    case "$var" in
      RE2C) tool=re2c version=$CK_PHP_RE2C_VERSION ;;
      YACC) tool=bison version=$CK_PHP_BISON_VERSION ;;
    esac
    [ -n "$version" ] || continue
    grep -q -E "^$var = " "$src/Makefile" ||
      ck_die "php: the Makefile in $src sets no $var, which the patches need"
    if grep -q -E "^$var = exit 0;" "$src/Makefile"; then
      ck_die "php: configure refused $tool ($version: too old, or not found), so the patched sources would not be regenerated; see config.log"
    fi
  done
}

# ck_php_version_check <src>: dies unless main/php_version.h still names the
# pinned version after the patches, which the smoke test and the release
# version rely on.
ck_php_version_check() {
  local src=$1 found
  found=$(sed -n 's/^#define PHP_VERSION "\(.*\)"$/\1/p' "$src/main/php_version.h") ||
    ck_die "php: cannot read $src/main/php_version.h"
  [ "$found" = "$CK_PHP_VERSION" ] ||
    ck_die "php: after the patches, main/php_version.h names PHP_VERSION '$found', not $CK_PHP_VERSION"
}

# ck_php_build <line>: builds the line from a fresh source tree into a fresh
# prefix. Loads the line, sets the hermetic environment and platform flags
# (left exported for relocation), and checks the stack is built.
ck_php_build() {
  local line=${1:-} os dir src prefix pin name version url sha size file archive
  local jobs cflags ldflags libs sdk epoch
  ck_check_line "$line"
  ck_php_line_load "$line"
  os=$(ck_os)
  ck_hermetic_env "$CK_PHP_STACK"
  ck_platform_env
  ck_php_stack_load

  CK_PHP_ICONV_DIR=
  if [ "$os" = macos ]; then
    # macOS has no /usr/include; iconv.h is only in the SDK, and libiconv
    # resolves to /usr/lib/libiconv.2.dylib through the SDK's stub.
    sdk=$(xcrun --show-sdk-path) || ck_die "php: xcrun --show-sdk-path failed"
    [ -f "$sdk/usr/include/iconv.h" ] || ck_die "php: no iconv.h in the SDK at $sdk"
    CK_PHP_ICONV_DIR="$sdk/usr"
  fi

  ck_pins_load --line "$line"
  pin=$(ck_pin php) || exit 1
  IFS=$'\t' read -r name version url sha size _ _ file <<<"$pin"
  [ "$version" = "$CK_PHP_VERSION" ] || ck_die "php: the line's pin is $version, lock line said $CK_PHP_VERSION"
  # shellcheck disable=SC2034 # read by relocate.sh
  CK_PHP_SOURCE_SHA256=$sha
  archive=$(ck_fetch "$name" "$version" "$url" "$sha" "$size" "$file") || exit 1

  dir=$(ck_php_dir "$line")
  src=$(ck_php_src_dir "$line")
  prefix=$(ck_php_prefix "$line")
  ck_run mkdir -p "$dir"
  ck_run rm -rf "$src" "$prefix" "$(ck_php_root "$line")"
  ck_unpack "$archive" "$src"
  [ -f "$src/configure" ] || ck_die "php: no configure script in $src"
  [ -f "$src/main/php_version.h" ] || ck_die "php: no main/php_version.h in $src"
  # The build date compilers bake in (__DATE__, __TIME__) comes from the
  # pinned source, read before patches touch any file, so a rebuild of the
  # same pin bakes the same date. Only the PHP stage sets it so far.
  epoch=$(ck_platform_mtime "$src/main/php_version.h") || exit 1
  export SOURCE_DATE_EPOCH="$epoch"
  ck_php_apply_patches "$src" "$line"
  ck_php_version_check "$src"

  ck_php_configure_args "$line"
  cflags=$(ck_php_line_cflags "$line")
  # shellcheck disable=SC2153 # LDFLAGS comes from ck_platform_env
  ldflags=$LDFLAGS
  if [ "$os" = linux ]; then
    # Drops any library nothing uses, such as a libcrypt that configure
    # found but the bundled crypt never calls.
    ldflags="$ldflags -Wl,--as-needed"
  fi
  libs=''
  if [ "$os" = macos ] && [ "$line" = 7.4 ]; then
    # 7.4's configure no longer finds the resolver (res_9_*, dns_*) with
    # today's clang, so ext/standard/dns.c would not link. It drops -l from
    # LDFLAGS; LIBS reaches the link line.
    libs=-lresolv
  fi
  jobs=$(ck_jobs)
  # configure records CFLAGS, LDFLAGS and LIBS in the Makefile.
  # shellcheck disable=SC2153 # CFLAGS and LDFLAGS come from ck_platform_env
  ck_php_run "$src" env CFLAGS="$CFLAGS${cflags:+ $cflags}" LDFLAGS="$ldflags" LIBS="$libs" \
    ./configure "${CK_PHP_CONFIGURE[@]}"
  ck_php_generators_check "$src"
  ck_php_run "$src" make -j"$jobs"
  ck_php_run "$src" make install
  for file in bin/php bin/php-cgi sbin/php-fpm; do
    [ -f "$prefix/$file" ] || ck_die "php: make install wrote no $prefix/$file"
  done
  ck_log "php: $CK_PHP_VERSION built into $prefix"
}
