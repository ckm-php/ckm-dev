# shellcheck shell=bash
# Shared libcurl for PHP, against the stack's OpenSSL and zlib only.

# Every optional library is turned off. No CA path baked in (PHP passes curl.cainfo).
# The curl tools are removed: on the hermetic PATH they would break later downloads.
ck_dep_curl() {
  local version src jobs prefix=$CK_DEPS_PREFIX
  version=$(ck_dep_version curl)
  if ck_dep_is_built curl "$version"; then return 0; fi
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack curl "$version")
  ck_dep_need "$src/configure"
  ck_dep_run "$src" ./configure \
    --prefix="$prefix" \
    --enable-shared \
    --disable-static \
    --disable-dependency-tracking \
    --with-openssl="$prefix" \
    --with-zlib="$prefix" \
    --without-ca-bundle \
    --without-ca-path \
    --without-ca-fallback \
    --without-libpsl \
    --without-brotli \
    --without-zstd \
    --without-libidn2 \
    --without-nghttp2 \
    --without-nghttp3 \
    --without-ngtcp2 \
    --without-libssh \
    --without-libssh2 \
    --without-librtmp \
    --without-libgsasl \
    --without-gssapi \
    --disable-ldap \
    --disable-ldaps \
    --disable-docs \
    --disable-manual
  ck_dep_run "$src" make -j"$jobs"
  ck_dep_run "$src" make install
  ck_run rm -f "$prefix/bin/curl" "$prefix/bin/wcurl"
  ck_dep_finish curl "$version" libcurl
}
