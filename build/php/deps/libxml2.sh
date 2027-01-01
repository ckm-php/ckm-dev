# shellcheck shell=bash
# Shared libxml2 for PHP: 2.11 legacy, 2.15 current (different sonames).

# The flags cover both series. Our zlib, the system iconv; no Python, ICU, readline or network.
ck_dep_libxml2() {
  local version src jobs
  version=$(ck_dep_version libxml2)
  if ck_dep_is_built libxml2 "$version"; then return 0; fi
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack libxml2 "$version")
  ck_dep_need "$src/configure"
  ck_dep_run "$src" ./configure \
    --prefix="$CK_DEPS_PREFIX" \
    --enable-shared \
    --disable-static \
    --disable-dependency-tracking \
    --with-zlib="$CK_DEPS_PREFIX" \
    --without-python \
    --without-lzma \
    --without-icu \
    --without-readline \
    --without-history \
    --without-http \
    --without-ftp
  ck_dep_run "$src" make -j"$jobs"
  ck_dep_run "$src" make install
  ck_dep_finish libxml2 "$version" libxml2
}
