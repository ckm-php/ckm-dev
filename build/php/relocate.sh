# shellcheck shell=bash
# Relocation: turns PHP's install prefix into the archive tree
# $(ck_php_root <line>) that build/php/README.md describes, and keeps the
# library licences the archive ships. Sourced by build.sh after php.sh,
# pecl.sh and audit.sh.
#
# - bin/php, bin/php-fpm, bin/php-cgi, and ext/<name>.so from PHP's
#   extension folder, which also holds pecl.sh's out-of-tree extensions.
# - lib/<soname>: exactly the libraries from the stack that bin/ and ext/
#   need, followed transitively, copied as real files under the name they
#   are linked by. A library that is neither in the stack nor an allowed
#   system library stops the build.
# - Linux: strip debug info, then DT_RPATH $ORIGIN/../lib (bin, ext) or
#   $ORIGIN (lib) with patchelf --force-rpath, so LD_LIBRARY_PATH never wins.
# - macOS: strip debug info, then @rpath install names, one LC_RPATH of
#   @loader_path/../lib (bin, ext) or @loader_path (lib), then an ad-hoc
#   signature, since changing a load command breaks the old one.
# - etc/php.ini-{development,production}, etc/ssl/cert.pem, licenses/
#   (with PHP's README.REDIST.BINS, each out-of-tree extension's source
#   licence and, for an end-of-life line, the notice of its security
#   backports), ck-runtime.json (with the runner image, the out-of-tree
#   extensions' sources, the patches and their source, and the generators
#   they needed); mode 0755 for folders and object files, 0644 for the rest.
#
# Call the functions as plain commands, never in an `if`, `&&` or `||`.

if [ -n "${CK_RELOCATE_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_PHP_SH_LOADED:-}" ] || [ -z "${CK_PECL_SH_LOADED:-}" ] || [ -z "${CK_AUDIT_SH_LOADED:-}" ]; then
  echo "ck-build: error: source php.sh, pecl.sh and audit.sh before relocate.sh" >&2
  exit 1
fi
CK_RELOCATE_SH_LOADED=1

# Pins that are build tools or data, not linked libraries.
readonly CK_RELOCATE_NOT_LIBRARIES="pkgconf patchelf cacert"

# ck_stack_library <name>: true when <name> is a library the PHP stack builds
# and links, not a build tool, data or another runtime's input.
ck_stack_library() {
  ck_stack_builds "$1" && ! ck_in_list "$1" "$CK_RELOCATE_NOT_LIBRARIES"
}

# The module API of the relocated build, from PHP's extension folder name.
CK_PHP_MODULE_API=

# The licences/ folder of an end-of-life line's security backports notice;
# audit.sh requires it exactly when ck-runtime.json names backports.
readonly CK_PHP_BACKPORTS_LICENSE_DIR=php-security-backports
# The licences/ folder of the notice for single CVE fixes taken from
# AlmaLinux's package; audit.sh requires it exactly when ck-runtime.json
# lists them.
readonly CK_PHP_CVE_BACKPORTS_LICENSE_DIR=php-cve-backports
readonly CK_PHP_CVE_BACKPORTS_SOURCE=https://git.almalinux.org/rpms/php

# ck_licence_files <folder>: prints the top-level licence and notice files
# of an unpacked source tree, one per line.
ck_licence_files() {
  local path
  for path in "$1"/LICEN[CS]E* "$1"/COPYING* "$1"/COPYRIGHT* "$1"/Copyright* "$1"/NOTICE*; do
    if [ -f "$path" ] && [ ! -L "$path" ]; then printf '%s\n' "$path"; fi
  done
}

# ck_libpq_notices <source tree>: the licence comments of the files in
# src/port and src/common that have terms of their own. All of them, since
# which ones libpq links depends on the platform.
ck_libpq_notices() {
  local src=$1 path found=0
  for path in "$src"/src/port/*.[ch] "$src"/src/common/*.[ch]; do
    grep -q -E 'Redistribution and use|Permission to use, copy|Boost Software License' "$path" || continue
    found=1
    printf '==== %s ====\n' "${path#"$src"/}"
    awk '
      /\/\*/ && !inside { inside = 1; block = "" }
      inside { block = block $0 "\n" }
      inside && /\*\// {
        inside = 0
        if (block ~ /Copyright|Redistribution and use|Permission to use|Boost Software License/) printf "%s", block
      }
    ' "$path" || ck_die "deps licences: awk failed on $path"
    printf '\n'
  done
  [ "$found" = 1 ] || ck_die "deps licences: no licence notice in $src/src/port or $src/src/common"
}

# ck_ships_libpq <root>: true when relocation put libpq in lib/. A line
# without pgsql links none, although its stack builds one.
ck_ships_libpq() {
  local path
  for path in "$1"/lib/libpq.*; do
    if [ -f "$path" ]; then return 0; fi
  done
  return 1
}

# ck_deps_save_licenses: after ck_deps_build, copies each library's licence
# files from its source tree into <prefix>/share/ck-licenses/<name>-<version>/,
# which travels with the prefix to the PHP stage. A prefix restored with the
# folder already there keeps it.
ck_deps_save_licenses() {
  local name version src dest files path prefix=${CK_DEPS_PREFIX:-}
  if [ -z "$prefix" ] || [ -z "${CK_STACK:-}" ]; then
    ck_die "deps licences: run ck_deps_build first"
  fi
  while IFS=$'\t' read -r name version _; do
    if ! ck_stack_library "$name"; then continue; fi
    dest="$prefix/share/ck-licenses/$name-$version"
    src="$(ck_src_dir "$CK_STACK")/$name-$version"
    if [ ! -d "$src" ]; then
      [ -d "$dest" ] || ck_die "deps licences: no source tree for $name $version and no saved licence; rebuild the stack"
      continue
    fi
    files=$(ck_licence_files "$src") || exit 1
    ck_run rm -rf "$dest"
    ck_run mkdir -p "$dest"
    if [ -z "$files" ]; then
      case "$name" in
        sqlite)
          # The autoconf tarball ships no licence file: SQLite is public domain.
          printf '%s\n' "SQLite $version is in the public domain." \
            "See https://www.sqlite.org/copyright.html." >"$dest/NOTICE"
          ;;
        *) ck_die "deps licences: no licence file in $src" ;;
      esac
    fi
    while IFS= read -r path; do
      [ -n "$path" ] || continue
      ck_run cp "$path" "$dest/${path##*/}"
    done <<<"$files"
    case "$name" in
      postgresql)
        # Only libpq is built from this source (deps/libpq.sh).
        ck_libpq_notices "$src" >"$dest/port-and-common-NOTICES"
        printf '%s\n' \
          "lib/ holds libpq, PostgreSQL's client library, built from the" \
          "postgresql-$version source (src/interfaces/libpq and the parts of" \
          "src/common and src/port it links), unmodified. Licence: the PostgreSQL" \
          "Licence in COPYRIGHT. port-and-common-NOTICES holds the notices of the" \
          "files in src/common and src/port that have terms of their own (not all of" \
          "them are linked)." >"$dest/NOTICE"
        ;;
    esac
  done <<<"$CK_PINS"
}

# ck_relocate_copy_lib <root> <name>: copies <deps>/lib/<name>, following
# links, to <root>/lib/<name>. Dies when the stack has no such library.
ck_relocate_copy_lib() {
  local root=$1 name=$2
  case "$name" in
    '' | */* | .*) ck_die "relocate: not a library name: $name" ;;
  esac
  [ -f "$CK_DEPS_PREFIX/lib/$name" ] ||
    ck_die "relocate: $name is needed but is neither in the stack ($CK_DEPS_PREFIX/lib) nor an allowed system library"
  ck_run cp "$CK_DEPS_PREFIX/lib/$name" "$root/lib/$name"
  ck_run chmod 0755 "$root/lib/$name"
}

# ck_relocate_linux <root>: copies the closure, strips, sets DT_RPATH.
ck_relocate_linux() {
  local root=$1 i=0 file needed name folder patchelf="$CK_DEPS_PREFIX/bin/patchelf"
  local -a queue
  [ -x "$patchelf" ] || ck_die "relocate: no patchelf in the stack: $patchelf"
  queue=("$root"/bin/* "$root"/ext/*.so)
  while [ "$i" -lt "${#queue[@]}" ]; do
    file=${queue[$i]}
    i=$((i + 1))
    needed=$(ck_elf_needed "$file") || exit 1
    while IFS= read -r name; do
      [ -n "$name" ] || continue
      case "$name" in
        libcrypt.so*) ck_die "relocate: $file links $name; PHP's bundled crypt must be used" ;;
      esac
      if ck_in_list "$name" "$CK_AUDIT_LINUX_SYSTEM"; then continue; fi
      if [ -e "$root/lib/$name" ]; then continue; fi
      ck_relocate_copy_lib "$root" "$name"
      queue+=("$root/lib/$name")
    done <<<"$needed"
  done
  for file in "${queue[@]}"; do
    folder=$(ck_object_folder "$root" "$file") || exit 1
    # Strip before patchelf: strip can break a file patchelf has grown.
    ck_run strip --strip-debug "$file"
    ck_run "$patchelf" --force-rpath --set-rpath "$(ck_platform_rpath "$folder")" "$file"
  done
}

# ck_macos_bundled_name <file> <install name>: prints the lib/ name of a
# library the file links from the stack, nothing for an allowed system
# library, and dies for anything else.
ck_macos_bundled_name() {
  local file=$1 value=$2 name
  case "$value" in
    "$CK_DEPS_PREFIX/lib/"*) name=${value#"$CK_DEPS_PREFIX/lib/"} ;;
    @rpath/*) name=${value#@rpath/} ;;
    *)
      if ck_in_list "$value" "$CK_AUDIT_MACOS_SYSTEM"; then return 0; fi
      ck_die "relocate: $file links $value, which is neither in the stack nor an allowed system library"
      ;;
  esac
  case "$name" in
    '' | */* | .*) ck_die "relocate: $file links $value" ;;
  esac
  printf '%s\n' "$name"
}

# ck_relocate_macos <root>: copies the closure, strips, rewrites install
# names and rpaths, signs.
ck_relocate_macos() {
  local root=$1 i=0 file loads cmd value name folder
  local -a queue args
  queue=("$root"/bin/* "$root"/ext/*.so)
  while [ "$i" -lt "${#queue[@]}" ]; do
    file=${queue[$i]}
    i=$((i + 1))
    loads=$(ck_macho_loads "$file") || exit 1
    while IFS=$'\t' read -r cmd value; do
      case "$cmd" in
        LC_ID_DYLIB | LC_RPATH | MINOS | '') continue ;;
      esac
      name=$(ck_macos_bundled_name "$file" "$value") || exit 1
      [ -n "$name" ] || continue
      if [ -e "$root/lib/$name" ]; then continue; fi
      ck_relocate_copy_lib "$root" "$name"
      queue+=("$root/lib/$name")
    done <<<"$loads"
  done
  for file in "${queue[@]}"; do
    folder=$(ck_object_folder "$root" "$file") || exit 1
    ck_run strip -S "$file"
    loads=$(ck_macho_loads "$file") || exit 1
    args=()
    if [ "$folder" = lib ]; then args+=(-id "@rpath/${file##*/}"); fi
    while IFS=$'\t' read -r cmd value; do
      case "$cmd" in
        LC_RPATH) args+=(-delete_rpath "$value") ;;
        LC_ID_DYLIB | MINOS | '') ;;
        *)
          name=$(ck_macos_bundled_name "$file" "$value") || exit 1
          if [ -n "$name" ] && [ "$value" != "@rpath/$name" ]; then
            args+=(-change "$value" "@rpath/$name")
          fi
          ;;
      esac
    done <<<"$loads"
    if [ "${#args[@]}" -gt 0 ]; then ck_run install_name_tool "${args[@]}" "$file"; fi
    # Separate call: one call may not delete and add the same rpath.
    ck_run install_name_tool -add_rpath "$(ck_platform_rpath "$folder")" "$file"
    ck_run codesign --force --sign - "$file"
  done
}

# ck_php_licenses <root>: licenses/php/ (PHP's LICENSE, README.REDIST.BINS
# with the notices of the code PHP bundles into its binaries, and the
# licences of that code, flattened to one folder), licenses/<library>/ for
# each linked library, licenses/<source>/LICENSE for each out-of-tree
# extension's source, licenses/cacert/NOTICE.
ck_php_licenses() {
  local root=$1 src list rel name version dest saved dir
  src=$(ck_php_src_dir "$CK_PHP_LINE")
  dest="$root/licenses/php"
  ck_run mkdir -p "$dest"
  [ -f "$src/LICENSE" ] || ck_die "relocate: no LICENSE in $src"
  ck_run cp "$src/LICENSE" "$dest/LICENSE"
  [ -f "$src/README.REDIST.BINS" ] || ck_die "relocate: no README.REDIST.BINS in $src"
  ck_run cp "$src/README.REDIST.BINS" "$dest/README.REDIST.BINS"
  list=$(cd "$src" && find . \( -name tests -o -name test \) -prune -o -type f \
    \( -name 'LICENSE*' -o -name 'LICENCE*' -o -name 'COPYING*' \) -print | LC_ALL=C sort) ||
    ck_die "relocate: cannot list licence files in $src"
  while IFS= read -r rel; do
    rel=${rel#./}
    case "$rel" in '' | LICENSE) continue ;; esac
    name=${rel//\//-}
    case "$name" in
      *[!A-Za-z0-9._-]*) ck_die "relocate: unexpected licence file name: $rel" ;;
    esac
    ck_run cp "$src/$rel" "$dest/$name"
  done <<<"$list"

  while IFS=$'\t' read -r name version _; do
    if ! ck_stack_library "$name"; then continue; fi
    if [ "$name" = postgresql ] && ! ck_ships_libpq "$root"; then continue; fi
    saved="$CK_DEPS_PREFIX/share/ck-licenses/$name-$version"
    [ -d "$saved" ] || ck_die "relocate: no saved licence for $name $version in $saved; rebuild the stack"
    ck_run mkdir -p "$root/licenses/$name"
    for rel in "$saved"/*; do
      if [ -f "$rel" ] && [ ! -L "$rel" ]; then ck_run cp "$rel" "$root/licenses/$name/${rel##*/}"; fi
    done
    [ -n "$(ls -A "$root/licenses/$name")" ] || ck_die "relocate: $saved is empty"
  done <<<"$CK_PHP_STACK_PINS"

  while IFS=$'\t' read -r _ name _ _ _ _ dir; do
    [ -n "$name" ] || continue
    ck_run mkdir -p "$root/licenses/$name"
    ck_run cp "$dir/LICENSE" "$root/licenses/$name/LICENSE"
  done <<<"$CK_PECL_BUILT"

  if [ "$CK_PHP_BACKPORTS_COMMIT" != none ]; then
    ck_run mkdir -p "$root/licenses/$CK_PHP_BACKPORTS_LICENSE_DIR"
    printf '%s\n' \
      "The PHP source of this build is php.net's php-$CK_PHP_VERSION tarball plus the" \
      "security backports of $CK_PHP_BACKPORTS_REPO," \
      "branch $CK_PHP_BACKPORTS_BRANCH, commit $CK_PHP_BACKPORTS_COMMIT, applied as" \
      "build/php/patches/$CK_PHP_LINE/$CK_PHP_SECURITY_PATCH (sha256 $CK_PHP_SECURITY_SHA256)." \
      "The backports are PHP's own code, under the PHP License in licenses/php/LICENSE." \
      >"$root/licenses/$CK_PHP_BACKPORTS_LICENSE_DIR/NOTICE"
  fi

  if [ -n "$CK_PHP_BACKPORT_PINS" ]; then
    local id sha
    ck_run mkdir -p "$root/licenses/$CK_PHP_CVE_BACKPORTS_LICENSE_DIR"
    {
      printf '%s\n' \
        "This build of php-$CK_PHP_VERSION carries these security fixes from" \
        "AlmaLinux's PHP package, $CK_PHP_CVE_BACKPORTS_SOURCE, each at a reviewed commit" \
        "pinned in catalog/sources.lock.json:"
      while read -r id sha; do
        [ -n "$id" ] || continue
        printf '  %s: build/php/patches/%s/0001-%s.patch (sha256 %s)\n' \
          "$id" "$CK_PHP_LINE" "$id" "$sha"
      done <<<"$CK_PHP_BACKPORT_PINS"
      printf '%s\n' "The fixes are PHP's own code, under the PHP License in licenses/php/LICENSE."
    } >"$root/licenses/$CK_PHP_CVE_BACKPORTS_LICENSE_DIR/NOTICE"
  fi

  ck_run mkdir -p "$root/licenses/cacert"
  printf '%s\n' \
    "etc/ssl/cert.pem is the CA certificate bundle that the curl project" \
    "extracts from Mozilla's NSS (https://curl.se/ca/), version $CK_PHP_CACERT_VERSION," \
    "unmodified. Licence: $CK_PHP_CACERT_LICENSE (https://mozilla.org/MPL/2.0/). The file" \
    "is its own source form." >"$root/licenses/cacert/NOTICE"
}

# ck_json_str <text>: prints the text as a JSON string. Dies on control
# characters, which no field here should hold.
ck_json_str() {
  local text=$1
  case "$text" in
    *[[:cntrl:]]*) ck_die "relocate: control character in a ck-runtime.json value: $text" ;;
  esac
  text=${text//\\/\\\\}
  text=${text//\"/\\\"}
  printf '"%s"' "$text"
}

# ck_json_list <space-separated words>: prints a JSON array of strings.
ck_json_list() {
  local word sep='' out
  local -a words
  read -r -a words <<<"$1"
  printf '['
  for word in ${words[@]+"${words[@]}"}; do
    out=$(ck_json_str "$word") || exit 1
    printf '%s%s' "$sep" "$out"
    sep=', '
  done
  printf ']'
}

# ck_php_json_or_null <text>: prints the text as a JSON string, or null when
# it is empty.
ck_php_json_or_null() {
  if [ -z "$1" ]; then
    echo null
  else
    ck_json_str "$1"
  fi
}

# ck_php_runner: prints the GitHub runner image that runs the build, as
# <ImageOS>/<ImageVersion> (the runner-images release tag), or unknown
# outside a GitHub runner.
# shellcheck disable=SC2154 # ImageOS and ImageVersion come from the runner
ck_php_runner() {
  if [ -n "${ImageOS:-}" ] && [ -n "${ImageVersion:-}" ]; then
    printf '%s/%s\n' "$ImageOS" "$ImageVersion"
  else
    echo unknown
  fi
}

# ck_php_runtime_json <root>: writes <root>/ck-runtime.json.
ck_php_runtime_json() {
  local root=$1 os cpu toolchain baseline name version sha license sep='' cacert_sha runner
  local s_release s_build s_php s_line s_os s_cpu s_api s_tool s_src l_builtin l_default l_optional l_patches
  local s_name s_version s_license s_sha libs='' s_ca_version s_ca_sha s_ca_license s_runner
  local ext commit s_ext s_commit sources='' sep_sources=''
  local patch_files='' sep_patches='' backports=null regen s_patch s_until i
  local b_source b_repo b_branch b_commit b_patch b_sha b_notice g_re2c g_bison g_conf
  local cve_backports='' sep_cve='' c_id c_sha s_cve_id s_cve_file s_cve_sha
  local -a patch_names patch_shas
  os=$(ck_os)
  cpu=$(ck_cpu)
  toolchain=$("$CC" --version) || ck_die "relocate: $CC --version failed"
  toolchain=${toolchain%%"$CK_AUDIT_NL"*}
  case "$os" in
    linux) baseline="{\"glibc\": \"$CK_AUDIT_GLIBC_MAX\"}" ;;
    macos) baseline="{\"macos\": \"$CK_AUDIT_MACOS_MIN\"}" ;;
  esac
  cacert_sha=$(ck_sha256 "$root/etc/ssl/cert.pem") || exit 1
  s_release=$(ck_json_str "$CK_PHP_RELEASE") || exit 1
  s_build=$(ck_json_str "$CK_PHP_BUILD") || exit 1
  s_php=$(ck_json_str "$CK_PHP_VERSION") || exit 1
  s_line=$(ck_json_str "$CK_PHP_LINE") || exit 1
  s_os=$(ck_json_str "$os") || exit 1
  s_cpu=$(ck_json_str "$cpu") || exit 1
  s_api=$(ck_json_str "$CK_PHP_MODULE_API") || exit 1
  s_tool=$(ck_json_str "$toolchain") || exit 1
  runner=$(ck_php_runner) || exit 1
  s_runner=$(ck_json_str "$runner") || exit 1
  s_src=$(ck_json_str "$CK_PHP_SOURCE_SHA256") || exit 1
  l_builtin=$(ck_json_list "$CK_PHP_BUILTIN") || exit 1
  l_default=$(ck_json_list "$CK_PHP_DEFAULT") || exit 1
  l_optional=$(ck_json_list "$CK_PHP_OPTIONAL") || exit 1
  l_patches=$(ck_json_list "$CK_PHP_PATCHES") || exit 1
  read -r -a patch_names <<<"$CK_PHP_PATCHES"
  read -r -a patch_shas <<<"$CK_PHP_PATCH_SHA256S"
  [ "${#patch_names[@]}" -eq "${#patch_shas[@]}" ] || ck_die "relocate: the patches and their SHA256s do not pair up"
  i=0
  while [ "$i" -lt "${#patch_names[@]}" ]; do
    s_patch=$(ck_json_str "${patch_names[$i]}") || exit 1
    s_sha=$(ck_json_str "${patch_shas[$i]}") || exit 1
    patch_files="$patch_files$sep_patches{\"name\": $s_patch, \"sha256\": $s_sha}"
    sep_patches=', '
    i=$((i + 1))
  done
  s_until=$(ck_json_str "$CK_PHP_SECURITY_UNTIL") || exit 1
  # One line: audit.sh reads it from the archive with system tools only.
  if [ "$CK_PHP_BACKPORTS_COMMIT" != none ]; then
    [ -n "$CK_PHP_SECURITY_SHA256" ] || ck_die "relocate: the lock pins backports, but no $CK_PHP_SECURITY_PATCH was applied"
    b_source=$(ck_json_str "$CK_PHP_PATCH_SOURCE") || exit 1
    b_repo=$(ck_json_str "$CK_PHP_BACKPORTS_REPO") || exit 1
    b_branch=$(ck_json_str "$CK_PHP_BACKPORTS_BRANCH") || exit 1
    b_commit=$(ck_json_str "$CK_PHP_BACKPORTS_COMMIT") || exit 1
    b_patch=$(ck_json_str "$CK_PHP_SECURITY_PATCH") || exit 1
    b_sha=$(ck_json_str "$CK_PHP_SECURITY_SHA256") || exit 1
    b_notice=$(ck_json_str "licenses/$CK_PHP_BACKPORTS_LICENSE_DIR/NOTICE") || exit 1
    backports="{\"source\": $b_source, \"repository\": $b_repo, \"branch\": $b_branch, \"commit\": $b_commit, \"patch\": $b_patch, \"patch_sha256\": $b_sha, \"notice\": $b_notice}"
  fi
  while read -r c_id c_sha; do
    [ -n "$c_id" ] || continue
    s_cve_id=$(ck_json_str "$c_id") || exit 1
    s_cve_file=$(ck_json_str "0001-$c_id.patch") || exit 1
    s_cve_sha=$(ck_json_str "$c_sha") || exit 1
    cve_backports="$cve_backports$sep_cve{\"id\": $s_cve_id, \"patch\": $s_cve_file, \"sha256\": $s_cve_sha}"
    sep_cve=', '
  done <<<"$CK_PHP_BACKPORT_PINS"
  g_re2c=$(ck_php_json_or_null "$CK_PHP_RE2C_VERSION") || exit 1
  g_bison=$(ck_php_json_or_null "$CK_PHP_BISON_VERSION") || exit 1
  g_conf=$(ck_php_json_or_null "$CK_PHP_AUTOCONF_VERSION") || exit 1
  regen="{\"re2c\": $g_re2c, \"bison\": $g_bison, \"buildconf\": $g_conf}"
  s_ca_version=$(ck_json_str "$CK_PHP_CACERT_VERSION") || exit 1
  s_ca_sha=$(ck_json_str "$cacert_sha") || exit 1
  s_ca_license=$(ck_json_str "$CK_PHP_CACERT_LICENSE") || exit 1
  while IFS=$'\t' read -r name version _ sha _ license _ _; do
    if ! ck_stack_library "$name"; then continue; fi
    if [ "$name" = postgresql ] && ! ck_ships_libpq "$root"; then continue; fi
    s_name=$(ck_json_str "$name") || exit 1
    s_version=$(ck_json_str "$version") || exit 1
    s_license=$(ck_json_str "$license") || exit 1
    s_sha=$(ck_json_str "$sha") || exit 1
    libs="$libs$sep
    {\"name\": $s_name, \"version\": $s_version, \"license\": $s_license, \"source_sha256\": $s_sha}"
    sep=,
  done <<<"$CK_PHP_STACK_PINS"
  while IFS=$'\t' read -r ext name version license sha commit _; do
    [ -n "$ext" ] || continue
    s_ext=$(ck_json_str "$ext") || exit 1
    s_name=$(ck_json_str "$name") || exit 1
    s_version=$(ck_json_str "$version") || exit 1
    s_license=$(ck_json_str "$license") || exit 1
    s_sha=$(ck_json_str "$sha") || exit 1
    s_commit=$(ck_json_str "$commit") || exit 1
    sources="$sources$sep_sources
    {\"extension\": $s_ext, \"name\": $s_name, \"version\": $s_version, \"license\": $s_license, \"source_sha256\": $s_sha, \"commit\": $s_commit}"
    sep_sources=,
  done <<<"$CK_PECL_BUILT"
  cat >"$root/ck-runtime.json" <<EOF
{
  "schema": 1,
  "name": "php",
  "version": $s_release,
  "php_version": $s_php,
  "line": $s_line,
  "build": $s_build,
  "os": $s_os,
  "cpu": $s_cpu,
  "thread_safety": "nts",
  "module_api": $s_api,
  "php_source_sha256": $s_src,
  "security_until": $s_until,
  "patches": $l_patches,
  "patch_files": [$patch_files],
  "security_backports": $backports,
  "cve_backports": [$cve_backports],
  "regenerated": $regen,
  "extensions": {
    "builtin": $l_builtin,
    "default": $l_default,
    "optional": $l_optional
  },
  "libraries": [$libs
  ],
  "extension_sources": [$sources
  ],
  "ca_bundle": {"version": $s_ca_version, "license": $s_ca_license, "sha256": $s_ca_sha},
  "baseline": $baseline,
  "toolchain": $s_tool,
  "runner": $s_runner
}
EOF
}

# ck_php_relocate <line>: builds $(ck_php_root <line>) from the prefix that
# ck_php_build installed, in the same process.
ck_php_relocate() {
  local line=${1:-} os prefix src root dirs dir path name have want
  local -a names
  if [ -z "$line" ] || [ "$line" != "$CK_PHP_LINE" ]; then
    ck_die "relocate: run ck_php_build $line first"
  fi
  [ "${CK_DEPS_PREFIX:-}" = "$(ck_deps_prefix "$CK_PHP_STACK")" ] || ck_die "relocate: run ck_php_build $line first"
  os=$(ck_os)
  prefix=$(ck_php_prefix "$line")
  src=$(ck_php_src_dir "$line")
  root=$(ck_php_root "$line")
  ck_run rm -rf "$root"
  for dir in bin ext lib etc/ssl licenses; do
    ck_run mkdir -p "$root/$dir"
  done
  ck_run cp "$prefix/bin/php" "$root/bin/php"
  ck_run cp "$prefix/bin/php-cgi" "$root/bin/php-cgi"
  ck_run cp "$prefix/sbin/php-fpm" "$root/bin/php-fpm"

  dirs=
  for path in "$prefix"/lib/php/extensions/no-debug-non-zts-*; do
    if [ -d "$path" ]; then dirs="$dirs $path"; fi
  done
  dirs=${dirs# }
  case "$dirs" in
    '' | *' '*) ck_die "relocate: expected one no-debug-non-zts-* extension folder in $prefix/lib/php/extensions, found '$dirs'" ;;
  esac
  CK_PHP_MODULE_API=${dirs##*-}
  case "$CK_PHP_MODULE_API" in
    '' | *[!0-9]*) ck_die "relocate: no module API in $dirs" ;;
  esac
  for path in "$dirs"/*.so; do
    [ -f "$path" ] || continue
    ck_run cp "$path" "$root/ext/${path##*/}"
  done
  # Autoconf only warns about an extension it skips, so compare.
  have=
  for path in "$root"/ext/*.so; do
    [ -f "$path" ] || continue
    name=${path##*/}
    have="$have${name%.so}$CK_AUDIT_NL"
  done
  have=$(printf '%s' "$have" | LC_ALL=C sort)
  read -r -a names <<<"$CK_PHP_DEFAULT $CK_PHP_OPTIONAL"
  want=$(printf '%s\n' ${names[@]+"${names[@]}"} | LC_ALL=C sort)
  if [ "$have" != "$want" ]; then
    ck_die "relocate: ext/ holds [${have//"$CK_AUDIT_NL"/ }], the line's default and optional extensions are [${want//"$CK_AUDIT_NL"/ }]"
  fi

  ck_run cp "$src/php.ini-development" "$root/etc/php.ini-development"
  ck_run cp "$src/php.ini-production" "$root/etc/php.ini-production"
  ck_run cp "$CK_PHP_CACERT" "$root/etc/ssl/cert.pem"

  ck_run chmod 0755 "$root"/bin/* "$root"/ext/*.so
  case "$os" in
    linux) ck_relocate_linux "$root" ;;
    macos) ck_relocate_macos "$root" ;;
  esac
  ck_php_licenses "$root"
  ck_php_runtime_json "$root"

  ck_run find "$root" -type d -exec chmod 0755 {} +
  ck_run find "$root/etc" "$root/licenses" "$root/ck-runtime.json" -type f -exec chmod 0644 {} +
  ck_run chmod 0755 "$root"/bin/* "$root"/ext/*.so "$root"/lib/*
  ck_log "relocate: $root is ready"
}
