# shellcheck shell=bash
# Linux build flags, sourced on Linux only; platform-macos.sh defines the same functions.
# Objects get DT_RUNPATH to the deps lib for the build; relocation replaces it with DT_RPATH.

if [ -n "${CK_PLATFORM_SH_LOADED:-}" ]; then
  return 0
fi
# shellcheck source=common.sh
. "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ "$(ck_os)" = linux ] || ck_die "platform-linux.sh sourced on $(uname -s)"
CK_PLATFORM_SH_LOADED=1

# Call once, right after ck_hermetic_env.
ck_platform_env() {
  [ -n "${CK_DEPS_PREFIX:-}" ] || ck_die "ck_platform_env: run ck_hermetic_env first"
  # The runner's GCC; its image sets the glibc floor.
  local cc=/usr/bin/gcc cxx=/usr/bin/g++
  [ -x "$cc" ] || ck_die "missing compiler: $cc"
  [ -x "$cxx" ] || ck_die "missing compiler: $cxx"
  export CC="$cc"
  export CXX="$cxx"
  # Keeps build paths out of __FILE__.
  export CFLAGS="-O2 -fPIC -ffile-prefix-map=$CK_BUILD_ROOT/="
  export CXXFLAGS="$CFLAGS"
  # DT_RUNPATH lets LD_LIBRARY_PATH win, so in-tree tools load their fresh libraries.
  export LDFLAGS="$LDFLAGS -Wl,-rpath,$CK_DEPS_PREFIX/lib -Wl,--enable-new-dtags"
}

ck_platform_shlib_ext() {
  echo so
}

ck_platform_rpath() {
  # shellcheck disable=SC2016 # $ORIGIN is for the loader, not the shell
  case "${1:-}" in
    bin | ext) echo '$ORIGIN/../lib' ;;
    lib) echo '$ORIGIN' ;;
    *) ck_die "ck_platform_rpath: not bin, ext or lib: ${1:-}" ;;
  esac
}

# Defaults point here; no account can create it, so opening gives ENOENT.
ck_platform_null_dir() {
  echo /proc/ck-dev-none
}

ck_platform_mtime() {
  local mtime
  mtime=$(stat -c %Y "${1:-}") || ck_die "cannot read the mtime of ${1:-}"
  case "$mtime" in
    '' | *[!0-9]*) ck_die "not an mtime for ${1:-}: $mtime" ;;
  esac
  echo "$mtime"
}
