# shellcheck shell=bash
# libpq: PostgreSQL's shared client library, linked by PHP (pgsql,
# pdo_pgsql), built from the `postgresql` pin against the stack's own
# OpenSSL and zlib. Only libpq, the headers its users include and pg_config
# are built: no server, client tools or contrib. Sourced by deps/all.sh.

# ck_dep_libpq: the stamp, the source folder and the saved licence keep the
# pin's name, postgresql (ck_stack_builds maps that pin to this recipe).
#
# - SYSCONFDIR, the one path libpq compiles in (the pg_service.conf folder,
#   read only when a connection names a service), is <null folder>/postgresql
#   (ck_platform_null_dir), which no account can create. The name holds
#   "postgres", so PostgreSQL appends no subfolder.
# - No ICU, readline, GSSAPI, LDAP, NLS or libcurl (the last four are off by
#   default): libpq links only the stack's libssl and libcrypto and the C
#   library. zlib is only for the tools not built here.
# - The release tarball ships no bison or flex output, and configure refuses
#   to run without both; building libpq runs bison for a generated header.
# - --disable-rpath: relocation sets every library search path.
# - pg_config stays in <prefix>/bin for PHP's configure, which is given the
#   prefix and so never searches the system for another one. The server and
#   internal headers (include/postgresql) and pg_service.conf.sample are
#   removed again.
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

  # PHP's configure reads the header and library folders from pg_config.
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
