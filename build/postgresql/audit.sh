#!/usr/bin/env bash
# Audits the PostgreSQL runtime tree before it is packed:
# - the layout: bin/, lib/, share/, licenses/ and ck-runtime.json, with the
#   programs and files the app runs, no ECPG, and no link or special file
#   anywhere;
# - every ELF file is x86-64, sits in bin/ or lib/, carries exactly its
#   relative DT_RPATH (the bundled Ubuntu libraries none) and no RUNPATH,
#   and links only the allowed host libraries or a file in lib/;
# - each one resolves with nothing missing, bundled names inside the tree
#   and host names in the system folder;
# - no file names the build folder or the home folder, and the only build
#   path any file holds is the configured prefix, which PostgreSQL bakes in.
# Prints the glibc floor.
set -euo pipefail

[[ $# == 2 ]] || { echo 'usage: audit.sh <runtime root> <build folder>' >&2; exit 2; }
root=$(cd "$1" && pwd -P)
build=$2
# build.sh's PG_PREFIX.
readonly PREFIX=/opt/ck-dev-build/postgresql
readonly BUNDLED=' libedit.so.2 libbsd.so.0 libmd.so.0 '
# The host's C library family, OpenSSL 3, zlib, and the terminfo library
# libedit needs, as Ubuntu 24.04 and later ship them.
readonly HOST=' libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 librt.so.1 ld-linux-x86-64.so.2 libssl.so.3 libcrypto.so.3 libz.so.1 libtinfo.so.6 '
# shellcheck disable=SC2016 # $ORIGIN is for the loader, not the shell
readonly BIN_RPATH='$ORIGIN/../lib' LIB_RPATH='$ORIGIN'
readonly PROGRAMS='postgres initdb pg_ctl psql pg_dump pg_dumpall pg_restore createdb dropdb createuser dropuser pg_isready pg_config'
readonly FILES='lib/libpq.so.5 lib/plpgsql.so lib/pgcrypto.so lib/dblink.so share/postgres.bki share/postgresql.conf.sample share/extension/plpgsql.control share/timezone/UTC'
readonly PATH_RE='/opt/ck-dev-build[A-Za-z0-9._+-]*(/[A-Za-z0-9._+-]*)?'

status=0
fail() {
  echo "audit: $*" >&2
  status=1
}

actual=$(find "$root" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort | tr '\n' ' ')
[[ $actual == 'bin ck-runtime.json lib licenses share ' ]] || fail "unexpected top-level entries: $actual"
odd=$(find "$root" ! -type f ! -type d -print)
[[ -z $odd ]] || fail "links or special files: $odd"
odd=$(find "$root/bin" "$root/lib" -mindepth 1 ! -type f -print)
[[ -z $odd ]] || fail "folders inside bin/ or lib/: $odd"
odd=$(find "$root" \( -name 'ecpg*' -o -name 'libecpg*' -o -name 'libpgtypes*' \) -print)
[[ -z $odd ]] || fail "ECPG files: $odd"
for name in $PROGRAMS; do
  [[ -f $root/bin/$name ]] || fail "bin/$name is missing"
done
for rel in $FILES; do
  [[ -f $root/$rel ]] || fail "$rel is missing"
done

floor=
floor_file=
while IFS= read -r -d '' file; do
  rel=${file#"$root"/}

  if grep -qaF -- "$build" "$file"; then
    fail "$rel contains the build folder $build"
  fi
  if [[ ${#HOME} -gt 1 ]] && grep -qaF -- "$HOME" "$file"; then
    fail "$rel contains the home folder $HOME"
  fi
  others=$(LC_ALL=C strings -a -n 8 "$file" | grep -oE "$PATH_RE" | grep -vxF "$PREFIX" | LC_ALL=C sort -u | tr '\n' ' ') || true
  [[ -z $others ]] || fail "$rel names $others(only $PREFIX may appear)"

  if ! LC_ALL=C readelf -h "$file" >/dev/null 2>&1; then
    case "$rel" in bin/* | lib/*) fail "$rel is not an ELF file" ;; esac
    continue
  fi
  case "$rel" in
    bin/*) want=$BIN_RPATH ;;
    lib/*)
      if [[ $BUNDLED == *" ${rel#lib/} "* ]]; then want=; else want=$LIB_RPATH; fi
      ;;
    *)
      fail "$rel is an ELF file outside bin/ and lib/"
      continue
      ;;
  esac

  header=$(LC_ALL=C readelf -hW "$file")
  [[ $header == *ELF64* && $header == *'Advanced Micro Devices X86-64'* ]] ||
    fail "$rel is not an x86-64 ELF64 file"
  if [[ $rel == bin/* ]]; then
    LC_ALL=C readelf -lW "$file" | grep -qF '[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]' ||
      fail "$rel does not use the standard loader"
  fi

  dynamic=$(LC_ALL=C readelf -dW "$file")
  if grep -qF '(RUNPATH)' <<<"$dynamic"; then
    fail "$rel has a RUNPATH"
  fi
  rpath=$(sed -n 's/.*(RPATH).*\[\(.*\)\]$/\1/p' <<<"$dynamic")
  [[ $rpath == "$want" ]] || fail "$rel has the RPATH '$rpath', expected '$want'"
  needed=$(awk '/\(NEEDED\)/ { gsub(/[][]/, "", $NF); print $NF }' <<<"$dynamic")
  while IFS= read -r lib; do
    [[ -n $lib ]] || continue
    if [[ $HOST == *" $lib "* ]]; then continue; fi
    [[ -f $root/lib/$lib ]] || fail "$rel links $lib, which is neither an allowed host library nor in lib/"
  done <<<"$needed"

  version=$(LC_ALL=C readelf --version-info -W "$file" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' |
    sed 's/^GLIBC_//' | sort -uV | tail -n 1) || true
  if [[ -n $version && ( -z $floor || $(printf '%s\n%s\n' "$floor" "$version" | sort -V | tail -n 1) != "$floor" ) ]]; then
    floor=$version
    floor_file=$rel
  fi

  # The bundled libraries resolve in their executable's search path, not
  # their own, so only the tree's own files are resolved here.
  if [[ -n $want ]]; then
    resolved=$(env -i PATH=/usr/bin:/bin ldd "$file" 2>&1) || {
      fail "ldd failed on $rel: $resolved"
      continue
    }
    # shellcheck disable=SC2034 # the address column, kept for readability
    while read -r name arrow path address; do
      [[ $arrow == '=>' ]] || continue
      if [[ $path == not ]]; then
        fail "$rel: $name is not found"
        continue
      fi
      path=$(realpath -m -- "$path")
      if [[ -f $root/lib/$name ]]; then
        [[ $path == "$root/lib/$name" ]] || fail "$rel: $name resolves to $path, not the tree's lib/$name"
      elif [[ $path != /usr/lib/x86_64-linux-gnu/* && $path != /lib/x86_64-linux-gnu/* ]]; then
        fail "$rel: $name resolves outside the system folder: $path"
      fi
    done <<<"$resolved"
  fi
done < <(find "$root" -type f -print0)

LC_ALL=C readelf -dW "$root/bin/psql" | grep -qF '[libedit.so.2]' || fail "psql does not link libedit.so.2"
if [[ -n $floor ]]; then
  echo "audit: glibc floor $floor (from $floor_file)" >&2
else
  fail "no file has glibc symbol versions"
fi

exit "$status"
