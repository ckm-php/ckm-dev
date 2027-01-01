# shellcheck shell=bash
# Shared libssl and libcrypto for PHP and curl (1.1.1 legacy, 3.x current).

# Configure takes CC and flags from the environment only without them on the command line.
# OPENSSLDIR points in the null folder; 3.x builds the legacy provider in, 1.1.1 the engines.
# The tool and c_rehash are removed so they never shadow the system's.
ck_dep_openssl() {
  local version src jobs os cpu target null
  local -a args
  version=$(ck_dep_version openssl)
  if ck_dep_is_built openssl "$version"; then return 0; fi
  os=$(ck_os)
  cpu=$(ck_cpu)
  case "$os-$cpu" in
    linux-x86_64) target=linux-x86_64 ;;
    linux-aarch64) target=linux-aarch64 ;;
    macos-aarch64) target=darwin64-arm64-cc ;;
    macos-x86_64) target=darwin64-x86_64-cc ;;
    *) ck_die "deps: no OpenSSL target for $os-$cpu" ;;
  esac
  null=$(ck_platform_null_dir)
  args=(
    "$target"
    --prefix="$CK_DEPS_PREFIX"
    --openssldir="$null/ssl"
    --libdir=lib
    shared
    no-tests
  )
  case "$version" in
    1.1.1*) args+=(no-dynamic-engine) ;;
    *) args+=(no-module no-docs) ;;
  esac
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack openssl "$version")
  ck_dep_need "$src/Configure"
  ck_dep_run "$src" ./Configure "${args[@]}"
  ck_dep_run "$src" make -j"$jobs"
  ck_dep_run "$src" make install_sw
  ck_run rm -f "$CK_DEPS_PREFIX/bin/openssl" "$CK_DEPS_PREFIX/bin/c_rehash"
  ck_dep_finish openssl "$version" libssl libcrypto
}
