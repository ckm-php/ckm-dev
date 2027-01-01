#!/usr/bin/env bash
# The PHP build pipeline's entry point (build/php/README.md). CI only.
#
#   build.sh deps <legacy|current>     the library stack, with licences
#   build.sh php <X.Y>                 needs the stack; builds, relocates, audits, smoke-tests
#                                      and packs; prints the archive and descriptor paths
#   build.sh audit <root>              T6, the static audit
#   build.sh bare-root <archive>       T7: runs it with no host libraries
#
# Only those paths go to stdout. Exit 1 on failure, 2 on bad usage.
#
# Environment: CK_RELEASE_BIN (deps, php), CK_JOBS, CK_CACHE_DIR.
# deps and php need a writable /opt/ck-dev-build; no script here runs sudo.

CK_BUILD_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=deps/all.sh
. "$CK_BUILD_DIR/deps/all.sh"
# shellcheck source=php.sh
. "$CK_BUILD_DIR/php.sh"
# shellcheck source=pecl.sh
. "$CK_BUILD_DIR/pecl.sh"
# shellcheck source=audit.sh
. "$CK_BUILD_DIR/audit.sh"
# shellcheck source=relocate.sh
. "$CK_BUILD_DIR/relocate.sh"
# shellcheck source=smoke.sh
. "$CK_BUILD_DIR/smoke.sh"
# shellcheck source=bare-root.sh
. "$CK_BUILD_DIR/bare-root.sh"

ck_build_usage() {
  cat >&2 <<'EOF'
usage: build.sh deps <legacy|current>
       build.sh php <X.Y>
       build.sh audit <root>
       build.sh bare-root <archive.tar.gz>
EOF
  exit 2
}

ck_build_needs_root() {
  local root
  root=$(ck_build_root)
  if [ -L "$root" ] || [ ! -d "$root" ] || [ ! -w "$root" ]; then
    ck_die "$root must be a writable folder; the workflow creates it on the runner"
  fi
}

ck_build_needs_release() {
  case "${CK_RELEASE_BIN:-}" in
    /*) ;;
    *) ck_die "set CK_RELEASE_BIN to the absolute path of ck-release" ;;
  esac
  [ -x "$CK_RELEASE_BIN" ] || ck_die "not executable: $CK_RELEASE_BIN"
}

# Paths go to fd 3, the original stdout.
ck_php_pack() {
  local line=$1 os cpu asset out root
  os=$(ck_os)
  cpu=$(ck_cpu)
  root=$(ck_php_root "$line")
  out=$(ck_out_dir)
  asset="php-$CK_PHP_RELEASE-$os-$cpu"
  ck_run mkdir -p "$out"
  ck_run ck_release pack "$root" --out "$out/$asset.tar.gz" --descriptor "$out/$asset.json" \
    --name php --version "$CK_PHP_RELEASE" --os "$os" --cpu "$cpu" --license "$CK_PHP_LICENSE"
  printf '%s\n' "$out/$asset.tar.gz" "$out/$asset.json" >&3
}

ck_build_main() {
  local command=${1:-} arg=${2:-} root
  [ "$#" -eq 2 ] || ck_build_usage
  case "$command" in
    deps)
      ck_check_stack "$arg"
      ck_build_needs_release
      ck_build_needs_root
      ck_deps_build "$arg"
      ck_deps_save_licenses
      ;;
    php)
      ck_check_line "$arg"
      ck_build_needs_release
      ck_build_needs_root
      ck_php_build "$arg"
      ck_pecl_build "$arg"
      ck_php_relocate "$arg"
      root=$(ck_php_root "$arg")
      ck_audit "$root"
      CK_PHP_EXPECT_BUILTIN=$CK_PHP_BUILTIN
      ck_smoke "$root" "$CK_PHP_VERSION"
      ck_php_pack "$arg"
      ;;
    audit)
      [ -d "$arg" ] || ck_die "not a folder: $arg"
      root=$(cd "$arg" && pwd -P) || ck_die "cannot resolve $arg"
      ck_audit "$root"
      ;;
    bare-root)
      ck_bare_root "$arg"
      ;;
    *) ck_build_usage ;;
  esac
}

# Keep stdout for the paths.
exec 3>&1 1>&2
ck_build_main "$@"
