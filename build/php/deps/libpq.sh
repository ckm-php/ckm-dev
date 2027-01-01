# shellcheck shell=bash
# libpq from the `postgresql` pin, against the stack's OpenSSL and zlib: only libpq, headers
# and pg_config.

# Stamp and licence keep the pin name, postgresql.
# SYSCONFDIR points in the null folder. The tarball needs bison. --disable-rpath because
# relocation sets paths. pg_config stays for PHP's configure; server headers are removed.
ck_dep_libpq() {
  local version src jobs null prefix=$CK_DEPS_PREFIX config_h define dir got
  version=$(ck_dep_version postgresql)
  if ck_dep_is_built postgresql "$version"; then return 0; fi
  ck_require_cmd perl bison flex
  null=$(ck_platform_null_dir)
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack postgresql "$version")
  ck_dep_need "$src/configure"
  ck_dep_run "$src" ./configure \
    --prefix="$prefix" \
    --sysconfdir="$null/postgresql" \
    --disable-rpath \
    --with-ssl=openssl \
    --with-zlib \
    --without-icu \
    --without-readline

  config_h="$src/src/include/pg_config.h"
  ck_dep_need "$config_h"
  for define in USE_OPENSSL HAVE_LIBZ; do
    grep -qE "^#define $define 1\$" "$config_h" || ck_die "deps: libpq: configure did not set $define"
  done
  for define in USE_ICU HAVE_LIBREADLINE ENABLE_GSS USE_LDAP ENABLE_NLS USE_LIBCURL; do
    if grep -qE "^#define $define( |\$)" "$config_h"; then
      ck_die "deps: libpq: configure set $define"
    fi
  done

  ck_dep_run "$src" make -C src/interfaces/libpq -j"$jobs"
  ck_dep_run "$src" make -C src/bin/pg_config -j"$jobs"
  for dir in src/include src/interfaces/libpq src/bin/pg_config; do
    ck_dep_run "$src" make -C "$dir" install
  done
  ck_run rm -rf "$prefix/include/postgresql" "$prefix/share/postgresql"

  # PHP's configure reads these from pg_config.
  for dir in includedir libdir; do
    got=$("$prefix/bin/pg_config" --"$dir") || ck_die "deps: libpq: pg_config --$dir failed"
    case "$dir:$got" in
      "includedir:$prefix/include" | "libdir:$prefix/lib") ;;
      *) ck_die "deps: libpq: pg_config --$dir prints $got" ;;
    esac
  done
  ck_dep_need "$prefix/include/libpq-fe.h"
  ck_dep_finish postgresql "$version" libpq bin/pg_config
}
