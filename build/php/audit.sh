# shellcheck shell=bash
# T6, the static audit of a relocated PHP root (an unpacked archive or
# $(ck_php_root <line>)), and the object-file helpers relocation shares.
# Sourced by build.sh after lib/common.sh. It uses only system tools
# (readelf on Linux; otool, lipo and codesign on macOS), so it also runs on a
# fresh runner with no build root and no ck-release.
#
# ck_audit <root> checks, and reports every violation before it fails:
#
# - Layout: only bin/{php,php-fpm,php-cgi}, ext/*.so, lib/*, etc/, licenses/
#   and ck-runtime.json at the top; regular files and folders only (no
#   links, devices or hidden names); the executable bit on every object file
#   and on nothing else.
# - Linux, every ELF: built for this CPU; each DT_NEEDED is in lib/ or in
#   CK_AUDIT_LINUX_SYSTEM; libcrypt is never linked; DT_RPATH is exactly
#   $ORIGIN/../lib (bin, ext) or $ORIGIN (lib) and there is no DT_RUNPATH;
#   a library's soname is its file name; GLIBC_ versions at most
#   CK_AUDIT_GLIBC_MAX, GLIBCXX_ at most CK_AUDIT_GLIBCXX_MAX, and no
#   GLIBC_PRIVATE; a GNU_RELRO segment and a GNU_STACK segment that is not
#   executable; bin/ files are position-independent executables.
# - macOS, every Mach-O: arm64 only; each linked library is @rpath/<a file in
#   lib/> or in CK_AUDIT_MACOS_SYSTEM; a library's id is @rpath/<its name>;
#   exactly one LC_RPATH, @loader_path/../lib (bin, ext) or @loader_path
#   (lib); minimum macOS at most CK_AUDIT_MACOS_MIN; a valid signature;
#   bin/ files are PIE executables.
# - Every library in lib/ is linked by something.
# - No build path in any object file: see ck_audit_strings.
# - The defaults read at every start point into the null folder: see
#   ck_audit_null_dir.
# - An archive built with security backports names their source and commit
#   in a notice under licenses/: see ck_audit_backports. Single CVE fixes
#   from AlmaLinux's package are named in their own notice: see
#   ck_audit_cve_backports.
#
# Call the functions as plain commands, never in an `if`, `&&` or `||`.

if [ -n "${CK_AUDIT_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_COMMON_SH_LOADED:-}" ]; then
  echo "ck-build: error: source lib/common.sh before audit.sh" >&2
  exit 1
fi
CK_AUDIT_SH_LOADED=1

# The Linux baseline: the ubuntu-24.04 runner.
readonly CK_AUDIT_GLIBC_MAX=2.39
readonly CK_AUDIT_GLIBCXX_MAX=3.4.32
# The macOS baseline.
readonly CK_AUDIT_MACOS_MIN=12.0

# System libraries an archive may link on Linux: the glibc family, and
# libstdc++ and libgcc_s for ICU and intl.
readonly CK_AUDIT_LINUX_SYSTEM="libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2
librt.so.1 libresolv.so.2 libutil.so.1 ld-linux-x86-64.so.2 libstdc++.so.6
libgcc_s.so.1"

# System libraries and frameworks an archive may link on macOS. Xcode 16.4
# links libnetwork.dylib into PHP's resolver; it ships from macOS 10.15 on.
readonly CK_AUDIT_MACOS_SYSTEM="/usr/lib/libSystem.B.dylib
/usr/lib/libc++.1.dylib
/usr/lib/libiconv.2.dylib
/usr/lib/libresolv.9.dylib
/usr/lib/libnetwork.dylib
/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation
/System/Library/Frameworks/CoreServices.framework/Versions/A/CoreServices
/System/Library/Frameworks/Security.framework/Versions/A/Security
/System/Library/Frameworks/SystemConfiguration.framework/Versions/A/SystemConfiguration"

# Build paths no object file may contain: home folders, temporary build
# folders, /usr/local and package-manager prefixes. A folder under /tmp is
# refused, but not a file directly in it, which is a runtime default (the
# MySQL socket /tmp/mysql.sock). /opt is checked separately.
readonly CK_AUDIT_BAD_PATHS='/home/[A-Za-z0-9._-]+|/Users/[A-Za-z0-9._-]+|/tmp/[A-Za-z0-9._-]+/|/private/(tmp|var)/|/var/folders/|/usr/local|/nix/store/'

# The build-root strings an object file may hold, each matched whole: paths
# read only on demand or only when the relocation contract's settings are
# missing, and constants, the configure line and compiler flags that are
# never read. Everything else under /opt fails, including the defaults
# moved to the null folder (OpenSSL's ssl folder, PHP's ini folders).
readonly CK_AUDIT_BAKED_DEPS='/opt/ck-dev-build/deps/(legacy|current)'
readonly CK_AUDIT_BAKED_PHP='/opt/ck-dev-build/php/[0-9]+\.[0-9]+/prefix'
readonly CK_AUDIT_BAKED="^(/opt/ck-dev-build/\
|$CK_AUDIT_BAKED_DEPS/lib/engines-[0-9.]+\
|$CK_AUDIT_BAKED_DEPS/lib/ossl-modules\
|$CK_AUDIT_BAKED_DEPS/etc/xml/catalog\
|$CK_AUDIT_BAKED_DEPS/bin/pkgconf\
|$CK_AUDIT_BAKED_DEPS/lib/pkgconfig\
|$CK_AUDIT_BAKED_DEPS/share/pkgconfig\
|$CK_AUDIT_BAKED_DEPS/include\
|$CK_AUDIT_BAKED_PHP\
|$CK_AUDIT_BAKED_PHP/(bin|sbin|etc|var|lib/php|php/man|share/php)\
|$CK_AUDIT_BAKED_PHP/lib/php/extensions/no-debug-non-zts-[0-9]+\
)\$"
# The defaults read at every start, which must point into the null folder.
readonly CK_AUDIT_START_DEFAULTS="^($CK_AUDIT_BAKED_DEPS/ssl(/.*)?|/opt/ck-dev-build/php/[0-9]+\\.[0-9]+/no-ini(\\.d)?)\$"

readonly CK_AUDIT_NL=$'\n'

# The number of violations ck_audit found so far, and the names in lib/
# that the files checked so far link.
CK_AUDIT_ERRORS=0
CK_AUDIT_LINKED=

# ck_audit_fail <message...>: records one violation and goes on.
ck_audit_fail() {
  CK_AUDIT_ERRORS=$((CK_AUDIT_ERRORS + 1))
  printf 'ck-build: audit: %s\n' "$*" >&2
}

# ck_in_list <word> <list>: true when the word is one of the list's words.
ck_in_list() {
  local word=$1 item
  local -a items
  read -r -d '' -a items <<<"$2" || true
  for item in ${items[@]+"${items[@]}"}; do
    if [ "$item" = "$word" ]; then return 0; fi
  done
  return 1
}

# ck_version_le <a> <b>: true when dotted version a is at most b.
ck_version_le() {
  local a=$1 b=$2 x y
  while [ -n "$a" ] || [ -n "$b" ]; do
    x=${a%%.*}
    y=${b%%.*}
    case "$a" in *.*) a=${a#*.} ;; *) a= ;; esac
    case "$b" in *.*) b=${b#*.} ;; *) b= ;; esac
    case "${x:-0}${y:-0}" in *[!0-9]*) ck_die "not a dotted version: $1 or $2" ;; esac
    if [ "$((10#${x:-0}))" -lt "$((10#${y:-0}))" ]; then return 0; fi
    if [ "$((10#${x:-0}))" -gt "$((10#${y:-0}))" ]; then return 1; fi
  done
  return 0
}

# ck_is_elf <file>: true when the file starts with the ELF magic.
ck_is_elf() {
  local magic
  magic=$(LC_ALL=C head -c 4 "$1" | od -An -tx1 | tr -d ' \n') || return 1
  [ "$magic" = 7f454c46 ]
}

# ck_is_macho <file>: true when the file is a 64-bit Mach-O (or fat) file.
ck_is_macho() {
  local magic
  magic=$(LC_ALL=C head -c 4 "$1" | od -An -tx1 | tr -d ' \n') || return 1
  case "$magic" in
    cffaedfe | feedfacf | cafebabe | bebafeca) return 0 ;;
  esac
  return 1
}

# ck_elf_dynamic <file>: prints "<tag>\t<value>" for each NEEDED, RPATH,
# RUNPATH and SONAME entry, from `readelf -dW`.
ck_elf_dynamic() {
  local out line tag value
  out=$(LC_ALL=C readelf -dW "$1") || ck_die "readelf -d failed on $1"
  while IFS= read -r line; do
    case "$line" in
      *'(NEEDED)'*'['*']') tag=NEEDED ;;
      *'(RPATH)'*'['*']') tag=RPATH ;;
      *'(RUNPATH)'*'['*']') tag=RUNPATH ;;
      *'(SONAME)'*'['*']') tag=SONAME ;;
      *) continue ;;
    esac
    value=${line#*[}
    value=${value%]}
    printf '%s\t%s\n' "$tag" "$value"
  done <<<"$out"
}

# ck_elf_needed <file>: prints the file's DT_NEEDED names, one per line.
ck_elf_needed() {
  local dynamic tag value
  dynamic=$(ck_elf_dynamic "$1") || exit 1
  while IFS=$'\t' read -r tag value; do
    if [ "$tag" = NEEDED ]; then printf '%s\n' "$value"; fi
  done <<<"$dynamic"
}

# ck_elf_symbol_versions <file> <prefix>: prints each required symbol
# version that starts with <prefix>_ (GLIBC, GLIBCXX), one per line.
ck_elf_symbol_versions() {
  local out line word rest
  out=$(LC_ALL=C readelf -VW "$1") || ck_die "readelf -V failed on $1"
  while IFS= read -r line; do
    case "$line" in
      *"Name: $2_"*) ;;
      *) continue ;;
    esac
    rest=${line#*Name: }
    word=${rest%% *}
    printf '%s\n' "$word"
  done <<<"$out"
}

# ck_macho_loads <file>: prints "<command>\t<value>" for the file's
# LC_ID_DYLIB, every LC_*_DYLIB it links, LC_RPATH, and its minimum macOS
# (LC_BUILD_VERSION minos or LC_VERSION_MIN_MACOSX version), from
# `otool -l`.
ck_macho_loads() {
  local out line cmd='' key rest value
  out=$(otool -l "$1") || ck_die "otool -l failed on $1"
  while IFS= read -r line; do
    line=${line#"${line%%[! ]*}"}
    key=${line%% *}
    rest=${line#"$key"}
    rest=${rest#"${rest%%[! ]*}"}
    value=${rest%% (offset *}
    case "$key" in
      cmd) cmd=$value ;;
      name)
        case "$cmd" in
          LC_ID_DYLIB | LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB | \
            LC_LAZY_LOAD_DYLIB | LC_LOAD_UPWARD_DYLIB)
            printf '%s\t%s\n' "$cmd" "$value"
            ;;
        esac
        ;;
      path) if [ "$cmd" = LC_RPATH ]; then printf '%s\t%s\n' "$cmd" "$value"; fi ;;
      minos) if [ "$cmd" = LC_BUILD_VERSION ]; then printf 'MINOS\t%s\n' "$value"; fi ;;
      version) if [ "$cmd" = LC_VERSION_MIN_MACOSX ]; then printf 'MINOS\t%s\n' "$value"; fi ;;
    esac
  done <<<"$out"
}

# ck_object_folder <root> <file>: prints bin, ext or lib.
ck_object_folder() {
  local rel=${2#"$1"/}
  case "$rel" in
    bin/* | ext/* | lib/*) echo "${rel%%/*}" ;;
    *) ck_die "not in bin/, ext/ or lib/: $2" ;;
  esac
}

# ck_audit_tokens <file> <start>: prints each distinct string in the file
# that begins with <start> (an ERE with no metacharacters but the ones it
# means) and runs on over path characters, sorted. A string ends at the
# first other byte: NUL, a quote, '=', ':' or ','.
ck_audit_tokens() {
  local out status=0
  out=$(LC_ALL=C grep -a -o -E "$2[A-Za-z0-9._/+-]*" "$1" | LC_ALL=C sort -u) || status=$?
  case "$status" in
    0) printf '%s\n' "$out" ;;
    1) ;;
    *) ck_die "grep failed on $1" ;;
  esac
}

# ck_audit_strings <file>: records a violation for each build path in the
# file. Under /opt only the strings CK_AUDIT_BAKED names are allowed, and in
# PHP's own programs the stack's prefix, from the configure line that phpinfo
# prints (--with-pgsql=shared,<prefix>). They sit under /opt/ck-dev-build,
# which only root can create on a user's machine, and none is read at every
# start.
ck_audit_strings() {
  local file=$1 hits status opt line old
  status=0
  hits=$(LC_ALL=C grep -a -o -E "$CK_AUDIT_BAD_PATHS" "$file" | LC_ALL=C sort -u) || status=$?
  case "$status" in
    0) ;;
    1) hits= ;;
    *) ck_die "grep failed on $file" ;;
  esac
  case "$file" in
    */ext/fileinfo.so)
      # libmagic's built-in database describes these paths as text to
      # match; they are data, not where anything was built.
      hits=$(printf '%s\n' "$hits" | LC_ALL=C grep -v -x -E '/nix/store/|/usr/local') || { [ "$?" -eq 1 ] || ck_die "grep failed on $file"; }
      ;;
  esac
  if [ -n "$hits" ]; then
    ck_audit_fail "$file holds build paths: ${hits//"$CK_AUDIT_NL"/ }"
  fi
  opt=$(ck_audit_tokens "$file" /opt/) || exit 1
  case "$file" in
    */bin/php | */bin/php-cgi | */bin/php-fpm)
      opt=$(printf '%s\n' "$opt" | LC_ALL=C grep -v -x -E "$CK_AUDIT_BAKED_DEPS") || { [ "$?" -eq 1 ] || ck_die "grep failed on $file"; }
      ;;
  esac
  hits=
  old=
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    if [[ $line =~ $CK_AUDIT_BAKED ]]; then continue; fi
    if [[ $line =~ $CK_AUDIT_START_DEFAULTS ]]; then
      old="$old $line"
    else
      hits="$hits $line"
    fi
  done <<<"$opt"
  if [ -n "$old" ]; then
    ck_audit_fail "$file holds start-up defaults outside the null folder:$old"
  fi
  if [ -n "$hits" ]; then
    ck_audit_fail "$file holds paths under /opt that are not on the baked-string list:$hits"
  fi
}

# ck_audit_has_string <file> <string>: records a violation unless the file
# holds <string> as a whole string (see ck_audit_tokens).
ck_audit_has_string() {
  local tokens
  tokens=$(ck_audit_tokens "$1" "$2") || exit 1
  case "$CK_AUDIT_NL$tokens$CK_AUDIT_NL" in
    *"$CK_AUDIT_NL$2$CK_AUDIT_NL"*) ;;
    *) ck_audit_fail "$1 does not hold $2" ;;
  esac
}

# ck_audit_null_dir <root>: proves the defaults read at every start point
# into the null folder: OpenSSL's config folder in libcrypto, and PHP's ini
# path and scan folder in bin/php.
ck_audit_null_dir() {
  local root=$1 null file count=0
  null=$(ck_platform_null_dir)
  for file in "$root"/lib/libcrypto.*; do
    if [ -L "$file" ] || [ ! -f "$file" ]; then continue; fi
    count=$((count + 1))
    ck_audit_has_string "$file" "$null/ssl"
  done
  [ "$count" -eq 1 ] || ck_audit_fail "expected one libcrypto in lib/, found $count"
  if [ -f "$root/bin/php" ]; then
    ck_audit_has_string "$root/bin/php" "$null/php"
    ck_audit_has_string "$root/bin/php" "$null/php.d"
  fi
}

# The repository an end-of-life line's security backports may come from, and
# the notice folder relocate.sh writes for them.
readonly CK_AUDIT_BACKPORTS_REPO=https://github.com/remicollet/php-src-security
readonly CK_AUDIT_BACKPORTS_NOTICE=licenses/php-security-backports/NOTICE

# ck_audit_backports <root>: ck-runtime.json holds exactly one
# `"security_backports":` line. When it is null, there is no backports
# notice; otherwise it names the one allowed repository and a commit, and
# licenses/ holds the notice naming both. The line is the one relocate.sh
# writes, read with sed so the audit needs no JSON tool.
ck_audit_backports() {
  local root=$1 json="$1/ck-runtime.json" lines value repo commit notice
  notice="$root/$CK_AUDIT_BACKPORTS_NOTICE"
  if [ ! -f "$json" ]; then
    ck_audit_fail "missing ck-runtime.json, so the security backports cannot be checked"
    return 0
  fi
  lines=$(grep -c '^  "security_backports": ' "$json") || true
  if [ "$lines" != 1 ]; then
    ck_audit_fail "ck-runtime.json has $lines \"security_backports\" lines; expected one"
    return 0
  fi
  value=$(sed -n 's/^  "security_backports": \(.*\),$/\1/p' "$json") || ck_die "sed failed on $json"
  if [ "$value" = null ]; then
    if [ -e "${notice%/*}" ]; then
      ck_audit_fail "${notice%/*} is there, but ck-runtime.json names no security backports"
    fi
    return 0
  fi
  repo=$(printf '%s\n' "$value" | sed -n 's/.*"repository": "\([^"]*\)".*/\1/p')
  commit=$(printf '%s\n' "$value" | sed -n 's/.*"commit": "\([0-9a-f]\{40\}\)".*/\1/p')
  if [ "$repo" != "$CK_AUDIT_BACKPORTS_REPO" ]; then
    ck_audit_fail "ck-runtime.json's security backports come from '${repo:-nowhere}', not $CK_AUDIT_BACKPORTS_REPO"
  fi
  if [ -z "$commit" ]; then
    ck_audit_fail "ck-runtime.json's security backports name no 40-digit commit"
    return 0
  fi
  if [ -L "$notice" ] || [ ! -f "$notice" ]; then
    ck_audit_fail "the archive has security backports but no notice at $CK_AUDIT_BACKPORTS_NOTICE"
    return 0
  fi
  grep -q -F -- "commit $commit" "$notice" ||
    ck_audit_fail "$CK_AUDIT_BACKPORTS_NOTICE does not name commit $commit"
  grep -q -F -- "$CK_AUDIT_BACKPORTS_REPO" "$notice" ||
    ck_audit_fail "$CK_AUDIT_BACKPORTS_NOTICE does not name $CK_AUDIT_BACKPORTS_REPO"
}

readonly CK_AUDIT_CVE_BACKPORTS_NOTICE=licenses/php-cve-backports/NOTICE

# ck_audit_cve_backports <root>: ck-runtime.json holds exactly one
# `"cve_backports":` line. When its list is empty there is no notice for
# them; otherwise the notice names every listed id.
ck_audit_cve_backports() {
  local root=$1 json="$1/ck-runtime.json" lines value notice id
  notice="$root/$CK_AUDIT_CVE_BACKPORTS_NOTICE"
  if [ ! -f "$json" ]; then
    ck_audit_fail "missing ck-runtime.json, so the CVE backports cannot be checked"
    return 0
  fi
  lines=$(grep -c '^  "cve_backports": ' "$json") || true
  if [ "$lines" != 1 ]; then
    ck_audit_fail "ck-runtime.json has $lines \"cve_backports\" lines; expected one"
    return 0
  fi
  value=$(sed -n 's/^  "cve_backports": \(.*\),$/\1/p' "$json") || ck_die "sed failed on $json"
  if [ "$value" = '[]' ]; then
    if [ -e "${notice%/*}" ]; then
      ck_audit_fail "${notice%/*} is there, but ck-runtime.json lists no CVE backports"
    fi
    return 0
  fi
  if [ -L "$notice" ] || [ ! -f "$notice" ]; then
    ck_audit_fail "the archive has CVE backports but no notice at $CK_AUDIT_CVE_BACKPORTS_NOTICE"
    return 0
  fi
  while IFS= read -r id; do
    grep -q -F -- "$id" "$notice" || ck_audit_fail "$CK_AUDIT_CVE_BACKPORTS_NOTICE does not name $id"
  done < <(printf '%s\n' "$value" | grep -oE '"id": "[^"]*"' | sed 's/"id": "\(.*\)"/\1/')
  printf '%s\n' "$value" | grep -qE '"id": "[^"]+"' ||
    ck_audit_fail "ck-runtime.json's cve_backports list names no id"
}

# ck_audit_elf_hardening <file> <bin|ext|lib>: records a violation unless
# the file has a GNU_RELRO segment and a GNU_STACK segment without the
# execute flag, and, in bin/, is a position-independent executable (type
# DYN with a program interpreter). readelf names a PIE "DYN (Shared object
# file)" before binutils 2.38 and "DYN (Position-Independent Executable
# file)" after, so only DYN is matched.
ck_audit_elf_hardening() {
  local file=$1 folder=$2 header line type='' phdrs ptype rest flags count=0 relro=0 interp=0 stack=''
  header=$(LC_ALL=C readelf -hW "$file") || ck_die "readelf -h failed on $file"
  while IFS= read -r line; do
    case "$line" in
      *'Type:'*)
        type=${line#*Type:}
        type=${type#"${type%%[! ]*}"}
        ;;
    esac
  done <<<"$header"
  phdrs=$(LC_ALL=C readelf -lW "$file") || ck_die "readelf -l failed on $file"
  while IFS= read -r line; do
    read -r ptype _ _ _ _ _ rest <<<"$line" || true
    case "$ptype" in
      PHDR | INTERP | LOAD | DYNAMIC | NOTE | TLS | GNU_*) count=$((count + 1)) ;;
      *) continue ;;
    esac
    case "$ptype" in
      INTERP) interp=1 ;;
      GNU_RELRO) relro=1 ;;
      GNU_STACK)
        # Flg, then Align: drop the alignment; the flags may hold a space.
        flags=${rest% *}
        case "$flags" in
          *E*) stack='exec' ;;
          *) stack='noexec' ;;
        esac
        ;;
    esac
  done <<<"$phdrs"
  if [ "$count" -eq 0 ]; then
    ck_audit_fail "$file has no program headers; is readelf's output readable?"
    return 0
  fi
  [ "$relro" -eq 1 ] || ck_audit_fail "$file has no GNU_RELRO segment"
  case "$stack" in
    noexec) ;;
    exec) ck_audit_fail "$file has an executable stack (GNU_STACK)" ;;
    *) ck_audit_fail "$file has no GNU_STACK segment, so its stack is executable" ;;
  esac
  if [ "$folder" = bin ]; then
    case "$type" in
      DYN*) [ "$interp" -eq 1 ] || ck_audit_fail "$file is a shared object, not an executable" ;;
      *) ck_audit_fail "$file is not position-independent (type '$type')" ;;
    esac
  fi
}

# ck_audit_layout <root>: the folder and file rules.
ck_audit_layout() {
  local root=$1 path name found
  for path in "$root"/* "$root"/.*; do
    name=${path##*/}
    case "$name" in
      . | .. | '*' | '.*') [ -e "$path" ] || continue ;;
    esac
    case "$name" in
      bin | ext | lib | etc | licenses)
        if [ -L "$path" ] || [ ! -d "$path" ]; then ck_audit_fail "$name is not a folder"; fi
        ;;
      ck-runtime.json)
        if [ -L "$path" ] || [ ! -f "$path" ]; then ck_audit_fail "$name is not a file"; fi
        ;;
      . | ..) ;;
      *) ck_audit_fail "unexpected top-level entry: $name" ;;
    esac
  done
  for name in bin/php bin/php-fpm bin/php-cgi etc/php.ini-development etc/php.ini-production \
    etc/ssl/cert.pem licenses/php/LICENSE licenses/php/README.REDIST.BINS ck-runtime.json; do
    [ -f "$root/$name" ] || ck_audit_fail "missing $name"
  done
  found=$(find "$root" ! -type f ! -type d -print) || ck_die "find failed in $root"
  [ -z "$found" ] || ck_audit_fail "links or special files: ${found//"$CK_AUDIT_NL"/, }"
  found=$(find "$root" -name '.*' -print) || ck_die "find failed in $root"
  [ -z "$found" ] || ck_audit_fail "hidden names: ${found//"$CK_AUDIT_NL"/, }"
  for path in "$root"/bin/*; do
    [ -e "$path" ] || continue
    case "${path##*/}" in
      php | php-fpm | php-cgi) ;;
      *) ck_audit_fail "unexpected file in bin/: ${path##*/}" ;;
    esac
  done
  for path in "$root"/ext/*; do
    [ -e "$path" ] || continue
    case "${path##*/}" in
      *.so) ;;
      *) ck_audit_fail "unexpected file in ext/: ${path##*/}" ;;
    esac
  done
  found=$(find "$root/etc" "$root/licenses" "$root/ck-runtime.json" -type f -perm -0100 -print 2>/dev/null) || true
  [ -z "$found" ] || ck_audit_fail "executable files outside bin/, ext/ and lib/: ${found//"$CK_AUDIT_NL"/, }"
}

# ck_audit_linux_file <root> <file> <cpu>: the ELF rules for one file;
# adds the names in lib/ it links to CK_AUDIT_LINKED.
ck_audit_linux_file() {
  local root=$1 file=$2 cpu=$3 folder want header dynamic tag value rpaths='' runpath='' soname=''
  local needed=0 v versions max=
  folder=$(ck_object_folder "$root" "$file") || exit 1
  if ! ck_is_elf "$file"; then
    ck_audit_fail "$file is not an ELF file"
    return 0
  fi
  header=$(LC_ALL=C readelf -hW "$file") || ck_die "readelf -h failed on $file"
  case "$cpu:$header" in
    x86_64:*'Machine:'*'X86-64'*) ;;
    aarch64:*'Machine:'*'AArch64'*) ;;
    *) ck_audit_fail "$file is not built for $cpu" ;;
  esac
  dynamic=$(ck_elf_dynamic "$file") || exit 1
  while IFS=$'\t' read -r tag value; do
    case "$tag" in
      NEEDED)
        needed=$((needed + 1))
        case "$value" in
          libcrypt.so*) ck_audit_fail "$file links $value; PHP's bundled crypt must be used" ;;
          */*) ck_audit_fail "$file links a path: $value" ;;
          *)
            if [ -f "$root/lib/$value" ]; then
              CK_AUDIT_LINKED="$CK_AUDIT_LINKED $value"
            elif ! ck_in_list "$value" "$CK_AUDIT_LINUX_SYSTEM"; then
              ck_audit_fail "$file links $value, which is neither in lib/ nor an allowed system library"
            fi
            ;;
        esac
        ;;
      RPATH) rpaths="$rpaths|$value" ;;
      RUNPATH) runpath=$value ;;
      SONAME) soname=$value ;;
    esac
  done <<<"$dynamic"
  # Guards against a parse that silently finds nothing; libraries such as
  # ICU's data library may need nothing at all.
  if [ "$needed" -eq 0 ] && [ "$folder" = bin ]; then
    ck_audit_fail "$file has no DT_NEEDED entries; is readelf's output readable?"
  fi
  want=$(ck_platform_rpath "$folder")
  [ "$rpaths" = "|$want" ] || ck_audit_fail "$file has RPATH '${rpaths#|}', expected '$want'"
  [ -z "$runpath" ] || ck_audit_fail "$file has a RUNPATH ($runpath)"
  if [ "$folder" = lib ] && [ "$soname" != "${file##*/}" ]; then
    ck_audit_fail "$file has soname '$soname'; it must be its file name"
  fi
  versions=$(ck_elf_symbol_versions "$file" GLIBC) || exit 1
  while IFS= read -r v; do
    [ -n "$v" ] || continue
    case "$v" in
      GLIBC_PRIVATE) ck_audit_fail "$file needs GLIBC_PRIVATE" ;;
      GLIBC_[0-9]*)
        v=${v#GLIBC_}
        if ! ck_version_le "$v" "$CK_AUDIT_GLIBC_MAX"; then
          ck_audit_fail "$file needs GLIBC_$v, above the baseline $CK_AUDIT_GLIBC_MAX"
        fi
        max=$v
        ;;
      *) ck_audit_fail "$file needs an unknown glibc version $v" ;;
    esac
  done <<<"$versions"
  if [ -z "$max" ] && [ "${file##*/}" = php ]; then
    ck_audit_fail "$file needs no GLIBC_ versions; is readelf's output readable?"
  fi
  ck_audit_elf_hardening "$file" "$folder"
  versions=$(ck_elf_symbol_versions "$file" GLIBCXX) || exit 1
  while IFS= read -r v; do
    [ -n "$v" ] || continue
    v=${v#GLIBCXX_}
    case "$v" in
      *[!0-9.]* | '') ck_audit_fail "$file needs an unknown libstdc++ version $v" ;;
      *)
        if ! ck_version_le "$v" "$CK_AUDIT_GLIBCXX_MAX"; then
          ck_audit_fail "$file needs GLIBCXX_$v, above the baseline $CK_AUDIT_GLIBCXX_MAX"
        fi
        ;;
    esac
  done <<<"$versions"
}

# ck_audit_macos_file <root> <file>: the Mach-O rules for one file; adds
# the names in lib/ it links to CK_AUDIT_LINKED.
ck_audit_macos_file() {
  local root=$1 file=$2 folder want loads cmd value name archs header rpaths='' id='' minos=''
  folder=$(ck_object_folder "$root" "$file") || exit 1
  if ! ck_is_macho "$file"; then
    ck_audit_fail "$file is not a Mach-O file"
    return 0
  fi
  archs=$(lipo -archs "$file") || ck_die "lipo -archs failed on $file"
  [ "$archs" = arm64 ] || ck_audit_fail "$file is built for '$archs', expected arm64 only"
  loads=$(ck_macho_loads "$file") || exit 1
  while IFS=$'\t' read -r cmd value; do
    case "$cmd" in
      LC_ID_DYLIB) id=$value ;;
      LC_RPATH) rpaths="$rpaths|$value" ;;
      MINOS) minos=$value ;;
      LC_*DYLIB)
        case "$value" in
          @rpath/*)
            name=${value#@rpath/}
            case "$name" in
              */* | '') ck_audit_fail "$file links $value" ;;
              *)
                if [ -f "$root/lib/$name" ]; then
                  CK_AUDIT_LINKED="$CK_AUDIT_LINKED $name"
                else
                  ck_audit_fail "$file links $value, which is not in lib/"
                fi
                ;;
            esac
            ;;
          *)
            if ! ck_in_list "$value" "$CK_AUDIT_MACOS_SYSTEM"; then
              ck_audit_fail "$file links $value, which is neither @rpath/<lib> nor an allowed system library"
            fi
            ;;
        esac
        ;;
    esac
  done <<<"$loads"
  want=$(ck_platform_rpath "$folder")
  [ "$rpaths" = "|$want" ] || ck_audit_fail "$file has LC_RPATH '${rpaths#|}', expected '$want'"
  if [ "$folder" = lib ]; then
    [ "$id" = "@rpath/${file##*/}" ] || ck_audit_fail "$file has id '$id', expected @rpath/${file##*/}"
  fi
  if [ -z "$minos" ]; then
    ck_audit_fail "$file states no minimum macOS"
  elif ! ck_version_le "$minos" "$CK_AUDIT_MACOS_MIN"; then
    ck_audit_fail "$file needs macOS $minos, above the baseline $CK_AUDIT_MACOS_MIN"
  fi
  if ! codesign --verify --strict "$file"; then
    ck_audit_fail "$file has no valid signature"
  fi
  if [ "$folder" = bin ]; then
    header=$(otool -hv "$file") || ck_die "otool -hv failed on $file"
    case "$header" in
      *EXECUTE*) ;;
      *) ck_audit_fail "$file is not an executable (otool -hv)" ;;
    esac
    case "$header" in
      *[[:space:]]PIE | *[[:space:]]PIE[[:space:]]*) ;;
      *) ck_audit_fail "$file is not a PIE executable (otool -hv)" ;;
    esac
  fi
}

# ck_audit <root>: runs every check on the root and dies if any failed.
ck_audit() {
  local root=${1:-} os cpu file name
  case "$root" in
    /*) ;;
    *) ck_die "ck_audit: the root must be an absolute path: $root" ;;
  esac
  if [ -L "$root" ] || [ ! -d "$root" ]; then
    ck_die "ck_audit: not a folder: $root"
  fi
  os=$(ck_os)
  cpu=$(ck_cpu)
  case "$os" in
    linux) ck_require_cmd readelf od grep find ;;
    macos) ck_require_cmd otool lipo codesign od grep find ;;
  esac
  CK_AUDIT_ERRORS=0
  CK_AUDIT_LINKED=
  ck_log "audit: $root"
  ck_audit_layout "$root"
  for file in "$root"/bin/* "$root"/ext/* "$root"/lib/*; do
    # Links and other non-files were reported by the layout check.
    if [ -L "$file" ] || [ ! -f "$file" ]; then continue; fi
    [ -x "$file" ] || ck_audit_fail "$file is not executable"
    case "$os" in
      linux) ck_audit_linux_file "$root" "$file" "$cpu" ;;
      macos) ck_audit_macos_file "$root" "$file" ;;
    esac
    ck_audit_strings "$file"
  done
  ck_audit_null_dir "$root"
  ck_audit_backports "$root"
  ck_audit_cve_backports "$root"
  for file in "$root"/lib/*; do
    [ -e "$file" ] || continue
    name=${file##*/}
    ck_in_list "$name" "$CK_AUDIT_LINKED" || ck_audit_fail "lib/$name is linked by nothing"
  done
  [ "$CK_AUDIT_ERRORS" -eq 0 ] || ck_die "audit: $CK_AUDIT_ERRORS violations in $root"
  ck_log "audit: $root passed"
}
