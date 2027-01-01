# shellcheck shell=bash
# The stack's static pkg-config; never shipped.

# Installs pkgconf and a pkg-config alias that search only the prefix; system folders stay real,
# so its -I and -L flags are kept.
ck_dep_pkgconf() {
  local version src jobs prefix=$CK_DEPS_PREFIX
  version=$(ck_dep_version pkgconf)
  if ck_dep_is_built pkgconf "$version"; then return 0; fi
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack pkgconf "$version")
  ck_dep_need "$src/configure"
  ck_dep_run "$src" ./configure \
    --prefix="$prefix" \
    --disable-shared \
    --enable-static \
    --disable-dependency-tracking \
    --with-pkg-config-dir="$prefix/lib/pkgconfig:$prefix/share/pkgconfig" \
    --with-system-libdir=/usr/lib \
    --with-system-includedir=/usr/include
  ck_dep_run "$src" make -j"$jobs"
  ck_dep_run "$src" make install
  ck_run ln -sf pkgconf "$prefix/bin/pkg-config"
  ck_dep_finish pkgconf "$version" bin/pkgconf bin/pkg-config
}
