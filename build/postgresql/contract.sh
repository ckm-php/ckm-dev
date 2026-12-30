#!/usr/bin/env bash
# Runs a packed PostgreSQL archive from a folder it was never built in, with
# a space in its path and an empty environment, while the configured prefix
# does not exist, so only relocation can find share/ and lib/:
# - initdb as postgres with trust login, UTF-8, the builtin C.UTF-8 locale
#   and libc's C for collate and ctype, so no host locale is needed;
# - a server on a free loopback port and a private socket folder;
# - SELECT 1 through psql over TCP and over the socket, the builtin
#   provider, pgcrypto (host OpenSSL) and dblink (the tree's libpq, loaded by
#   the server), and pg_config's relocated folders;
# - a fast stop, never a kill.
# LD_BIND_NOW=1 makes every program bind all its symbols at start, so a gap
# in the bundled libraries fails here rather than at first use.
set -euo pipefail

[[ $# == 1 && $1 == /* && -f $1 ]] || { echo 'usage: contract.sh <absolute postgresql-<version>-linux-x86_64.tar.gz>' >&2; exit 2; }
archive=$1
die() {
  echo "contract: $*" >&2
  exit 1
}
# build.sh's PG_PREFIX.
readonly PREFIX=/opt/ck-dev-build/postgresql
[[ ! -e $PREFIX ]] || die "$PREFIX exists, so this run would not prove relocation"
for cmd in tar python3; do
  command -v "$cmd" >/dev/null 2>&1 || die "missing command: $cmd"
done

file=${archive##*/}
[[ $file == postgresql-*-linux-x86_64.tar.gz ]] || die "not a PostgreSQL archive name: $file"
version=${file#postgresql-}
version=${version%-linux-x86_64.tar.gz}
upstream=${version%%-*}

work=$(mktemp -d "${TMPDIR:-/tmp}/ck-postgresql-contract.XXXXXXXX")
# Unix socket paths are short; this one stays well inside the limit.
sock=$(mktemp -d /tmp/ck-pg.XXXXXX)
root="$work/moved tree/postgresql"
data="$work/data"
log="$work/server.log"
started=0

run() {
  env -i PATH=/usr/bin:/bin HOME="$work/home" LC_ALL=C TZ=UTC LD_BIND_NOW=1 "$@"
}

cleanup() {
  if [[ $started == 1 && -f $data/postmaster.pid ]]; then
    run "$root/bin/pg_ctl" -D "$data" -m fast -w -t 60 stop >&2 ||
      echo "contract: the server did not stop; it was left running (never killed): $data" >&2
  fi
  if [[ -f $data/postmaster.pid ]]; then
    return
  fi
  rm -rf -- "$work" "$sock"
}
trap cleanup EXIT

mkdir -p "$root" "$work/home"
tar -xzf "$archive" -C "$root" --no-same-owner
real=$(cd "$root" && pwd -P)

got=$(run "$root/bin/postgres" -V)
[[ $got == "postgres (PostgreSQL) $upstream" ]] || die "postgres -V printed '$got', expected PostgreSQL $upstream"
got=$(run "$root/bin/pg_config" --sharedir)
[[ $got == "$real/share" ]] || die "pg_config --sharedir is '$got', expected $real/share"
got=$(run "$root/bin/pg_config" --pkglibdir)
[[ $got == "$real/lib" ]] || die "pg_config --pkglibdir is '$got', expected $real/lib"

run "$root/bin/initdb" -D "$data" -U postgres --auth=trust -E UTF8 \
  --locale-provider=builtin --builtin-locale=C.UTF-8 --locale=C --no-sync --no-instructions >&2

port=$(python3 -I -c 'import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()')
[[ $port =~ ^[1-9][0-9]*$ && $port != 15432 ]] || die "no usable free port: $port"

started=1
run "$root/bin/pg_ctl" -D "$data" -l "$log" -w -t 60 \
  -o "-p $port -k $sock -c listen_addresses=127.0.0.1" start >&2 || {
  cat "$log" >&2 || true
  die "the server did not start"
}

sql() {
  run "$root/bin/psql" -X -v ON_ERROR_STOP=1 -At -h 127.0.0.1 -p "$port" -U postgres -d postgres -c "$1"
}
expect() {
  local got
  got=$(sql "$1") || die "psql failed on: $1"
  [[ $got == "$2" ]] || die "'$1' returned '$got', expected '$2'"
}

expect 'SELECT 1' 1
got=$(run "$root/bin/psql" -X -v ON_ERROR_STOP=1 -At -h "$sock" -p "$port" -U postgres -d postgres -c 'SELECT 2') ||
  die "psql over the socket failed"
[[ $got == 2 ]] || die "psql over the socket returned '$got'"
expect 'SHOW server_encoding' UTF8
expect "SELECT datlocprovider::text || ' ' || datlocale || ' ' || datcollate || ' ' || datctype FROM pg_database WHERE datname = 'postgres'" 'b C.UTF-8 C C'
sql 'CREATE EXTENSION pgcrypto' >/dev/null || die "pgcrypto did not load"
expect 'SELECT length(gen_random_bytes(16))' 16
sql 'CREATE EXTENSION dblink' >/dev/null || die "dblink did not load"
expect "SELECT x FROM dblink('host=$sock port=$port user=postgres dbname=postgres', 'SELECT 7') AS t(x int)" 7

run "$root/bin/pg_ctl" -D "$data" -m fast -w -t 60 stop >&2
[[ ! -f $data/postmaster.pid ]] || die "the server left its pid file after a fast stop"
started=0
echo "contract: PostgreSQL $upstream ran from a moved folder" >&2
