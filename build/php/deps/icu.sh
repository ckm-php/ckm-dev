# shellcheck shell=bash
# ICU4C shared libraries for PHP's intl: 74 on the legacy stack, 79 current.

# ICU's configure takes CC and flags from the environment. C++17 is required.
# Tools stay on for the data build; --enable-rpath gives macOS absolute install names.
ck_dep_icu() {
  local version src jobs os icu_src build candidate
  local -a args
  version=$(ck_dep_version icu)
  if ck_dep_is_built icu "$version"; then return 0; fi
  os=$(ck_os)
  args=(
    --prefix="$CK_DEPS_PREFIX"
    --enable-shared
    --disable-static
    --disable-samples
    --disable-tests
    --disable-extras
    --disable-layoutex
    --with-data-packaging=library
  )
  if [ "$os" = macos ]; then
    args+=(--enable-rpath)
  fi
  jobs=$(ck_jobs)
  src=$(ck_dep_unpack icu "$version")
  # ck_fetch_unpack drops the top folder; also accept icu4c/source/.
  icu_src=
  for candidate in "$src/source" "$src/icu4c/source"; do
    if [ -f "$candidate/configure" ]; then
      icu_src=$candidate
      break
    fi
  done
  [ -n "$icu_src" ] || ck_die "deps: icu: no source/configure under $src (did the archive layout change?)"
  build="$src/ck-build"
  ck_run rm -rf "$build"
  ck_run mkdir -p "$build"
  ck_dep_run "$build" env CXXFLAGS="$CXXFLAGS -std=c++17" \
    "$icu_src/configure" "${args[@]}"
  ck_dep_run "$build" make -j"$jobs"
  ck_dep_run "$build" make install
  ck_dep_finish icu "$version" libicuuc libicui18n libicuio libicudata
}
