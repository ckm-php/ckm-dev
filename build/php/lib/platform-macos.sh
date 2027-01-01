# shellcheck shell=bash
# macOS build flags, sourced on macOS only; platform-linux.sh defines the same functions.
# Dylibs get absolute install names for the build; relocation rewrites them to @rpath.

if [ -n "${CK_PLATFORM_SH_LOADED:-}" ]; then
  return 0
fi
# shellcheck source=common.sh
. "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ "$(ck_os)" = macos ] || ck_die "platform-macos.sh sourced on $(uname -s)"
CK_PLATFORM_SH_LOADED=1

readonly CK_MACOS_DEPLOYMENT_TARGET=12.0

# Call once, right after ck_hermetic_env.
ck_platform_env() {
  [ -n "${CK_DEPS_PREFIX:-}" ] || ck_die "ck_platform_env: run ck_hermetic_env first"
  # Apple's compilers, never Homebrew's.
  local cc=/usr/bin/clang cxx=/usr/bin/clang++
  local min="-mmacosx-version-min=$CK_MACOS_DEPLOYMENT_TARGET"
  [ -x "$cc" ] || ck_die "missing compiler: $cc"
  [ -x "$cxx" ] || ck_die "missing compiler: $cxx"
  export CC="$cc"
  export CXX="$cxx"
  # Covers calls that skip CFLAGS.
  export MACOSX_DEPLOYMENT_TARGET="$CK_MACOS_DEPLOYMENT_TARGET"
  # Keeps build paths out of __FILE__.
  export CFLAGS="-O2 -fPIC $min -ffile-prefix-map=$CK_BUILD_ROOT/="
  export CXXFLAGS="$CFLAGS"
  export LDFLAGS="$LDFLAGS $min -Wl,-headerpad_max_install_names"
}

ck_platform_shlib_ext() {
  echo dylib
}

ck_platform_rpath() {
  case "${1:-}" in
    bin | ext) echo '@loader_path/../lib' ;;
    lib) echo '@loader_path' ;;
    *) ck_die "ck_platform_rpath: not bin, ext or lib: ${1:-}" ;;
  esac
}

# Defaults point here; no account can create it, so opening gives ENOENT.
ck_platform_null_dir() {
  echo /System/ck-dev-none
}

ck_platform_mtime() {
  local mtime
  mtime=$(stat -f %m "${1:-}") || ck_die "cannot read the mtime of ${1:-}"
  case "$mtime" in
    '' | *[!0-9]*) ck_die "not an mtime for ${1:-}: $mtime" ;;
  esac
  echo "$mtime"
}
