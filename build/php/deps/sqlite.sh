# shellcheck shell=bash
# Shared SQLite for PHP from the autoconf tarball.

# autosetup refuses unknown options. COLUMN_METADATA enables getColumnMeta() table names;
# no readline; --soname=legacy gives libsqlite3.so.0.
ck_dep_sqlite() {
  local version src jobs os
  local -a args
  version=$(ck_dep_version sqlite)
  if ck_dep_is_built sqlite "$version"; then return 0; fi
  os=$(ck_os)
  args=(
    --prefix="$CK_DEPS_PREFIX"
    --disable-static
    --disable-readline
    --enable-fts4
    --enable-fts5
    --enable-rtree
  )
  if [ "$os" = linux ]; then
    args+=(--soname=legacy)
  fi
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack sqlite "$version")
  ck_dep_need "$src/configure"
  ck_dep_run "$src" env CFLAGS="$CFLAGS -DSQLITE_ENABLE_COLUMN_METADATA=1" \
    ./configure "${args[@]}"
  ck_dep_run "$src" make -j"$jobs"
  ck_dep_run "$src" make install
  ck_dep_finish sqlite "$version" libsqlite3
}
