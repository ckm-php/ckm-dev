# PostgreSQL runtime build

`PostgreSQL build` (`.github/workflows/postgresql-build.yml`) builds PostgreSQL for Linux x86_64 from its pinned release tarball (D26: Linux only; `build/platforms.sh runtime postgresql`). postgresql.org publishes no portable Linux binary, so this is a source build. `build.sh`:

- fetches and verifies six pins: the source tarball, patchelf, and the Ubuntu 24.04 packages `libedit2`, `libedit-dev`, `libbsd0` and `libmd0`. It also checks the commit the tarball was cut from;
- configures in a cleared environment with `--prefix=/opt/ck-dev-build/postgresql --disable-rpath --with-ssl=openssl --with-zlib --with-readline --with-libedit-preferred --without-icu`, then checks that `pg_config.h` and `LIBS` show OpenSSL, zlib and libedit, and no ICU, LZ4, zstd, LLVM or GNU readline;
- runs `make world-bin` and `make install-world-bin` into a staging folder, which covers the server, the client tools and contrib. It never creates the prefix;
- drops the headers, PGXS, the static libraries, the pkg-config files and ECPG (`ecpg`, `libecpg*`, `libpgtypes*`), and renames each shared library to its soname with no links;
- bundles `libedit.so.2`, `libbsd.so.0` and `libmd.so.0` with the bytes the pinned packages hold;
- strips its own ELF files, then sets `DT_RPATH` with the pinned patchelf: `$ORIGIN/../lib` on `bin/` and `$ORIGIN` on `lib/`. The bundled libraries carry none: the executable's `DT_RPATH` finds them;
- adds the licences and a provenance `ck-runtime.json`, audits the tree (`audit.sh`) and packs it with `ck-release pack`.

The tree holds `bin/` (the server, `initdb`, `pg_ctl`, `psql`, `pg_dump` and the other client tools), `lib/` (`libpq.so.5`, the server modules and contrib, the bundled three), `share/` (catalog bootstrap files, the bundled time zone data, `extension/`), `licenses/` and `ck-runtime.json`, which the app does not read.

## Build flags and the sysroot

PostgreSQL records `CC`, `CPPFLAGS`, `CFLAGS`, `LDFLAGS`, `LIBS` and its configure arguments, including any of its variables set in the environment, in `pg_config` and in the server's `pg_config()`. The private libedit sysroot therefore reaches the toolchain only through variables PostgreSQL never reads:

- `C_INCLUDE_PATH` for the headers;
- `LIBRARY_PATH` so that `-ledit` finds the pinned library. It names the sysroot's `usr/lib`: Debian's gcc searches `<entry>/x86_64-linux-gnu` ahead of the system folders but the entry itself after them, where a host `libedit-dev` would win;
- `LD_LIBRARY_PATH` so that `ld` finds libedit's own `libbsd` and `libmd` for its link-time check (the search `-rpath-link` would otherwise set).

Before configure, a test link under the same environment must take `editline/readline.h`, `libedit.so`, `libbsd.so.0` and `libmd.so.0` from the sysroot, or the build stops. No build tool loads libedit, libbsd or libmd, so `LD_LIBRARY_PATH` changes nothing else. No sysroot or build-folder path is written into a binary.

## Relocation

The install keeps the prefix's layout: `bin/` beside `share/` and `lib/`, with no `postgresql/` subfolders, since the prefix already names PostgreSQL. PostgreSQL finds `share/` and `lib/` relative to the running binary, so the tree works from any folder (`pg_config --sharedir` names the moved tree). The configured prefix is the fallback for a binary outside that layout, and libpq reads `<prefix>/etc/pg_service.conf` unless `PGSYSCONFDIR` is set. The prefix sits under the root-owned build root, which no user can create, so no baked path can point into a folder a user controls (as for PHP).

## Audit

`audit.sh` is static apart from `ldd`, and checks:

- the layout and the programs and files the app needs, and no ECPG file;
- no link or special file anywhere;
- every ELF file is an x86-64 ELF64 in `bin/` or `lib/`, and every program uses the standard loader;
- the exact `DT_RPATH`, with no `RUNPATH`;
- each needed library is the host's C library family, `libssl.so.3`, `libcrypto.so.3`, `libz.so.1` or `libtinfo.so.6` (libedit's), or a file in `lib/`;
- each file resolves under `ldd` with nothing missing, the tree's names inside the tree and the host's in the system folder;
- `psql` links libedit;
- no file names the build folder or the home folder, and the only `/opt/ck-dev-build` path in any file is the prefix itself.

It prints the glibc floor.

## Contract

`contract.sh <archive>` runs the packed archive, unpacked into a folder with a space in its path and with an empty environment, while `/opt/ck-dev-build/postgresql` does not exist. It covers:

- `postgres -V` and `pg_config`'s relocated folders;
- `initdb -U postgres --auth=trust -E UTF8 --locale-provider=builtin --builtin-locale=C.UTF-8 --locale=C`: the builtin provider gives `C.UTF-8`, and libc's `C` for collate and ctype needs no locale on the host;
- a server on a free loopback port with a private socket folder;
- `SELECT 1` through `psql` over TCP and over the socket;
- the builtin provider, `pgcrypto` (the host's OpenSSL), and `dblink`, which loads the tree's libpq into the server and connects back;
- a fast stop.

`LD_BIND_NOW=1` makes a gap in the bundled libraries fail at start. The script never kills the server. The workflow runs it after the build. There is no bare-root run, as for MySQL and Valkey.

After `contract.sh`, the workflow runs the CI Rust contract test (`install::tests::postgresql::postgresql_candidate_runs_through_the_service_manager`, `#[ignore]`d unless `CK_POSTGRESQL_ARCHIVE` names the candidate; `CK_POSTGRESQL_DESCRIPTOR` names its descriptor). It installs the packed archive in an isolated profile whose data folder has a space, on a free loopback port, through the supervisor's registry and service manager. It then checks:

- the one-time `initdb` (UTF-8, the built-in `C.UTF-8` locale) and `SELECT 1` through the `psql` launcher with nothing typed, and over the private socket;
- a row still there after the SIGINT stop and a restart;
- `ALTER SYSTEM` cannot move the server off loopback;
- no second `initdb`;
- an uninstall that keeps the data.

The workflow runs the test by its full path with `--exact` and fails unless exactly one test passed. It publishes nothing.

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of each input. `build.sh` checks the size and SHA-256 before it unpacks anything, and CI never refreshes the pins.

- **PostgreSQL 18.7:** `https://ftp.postgresql.org/pub/source/v18.7/postgresql-18.7.tar.bz2`, SHA-256 `441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd`. PostgreSQL signs nothing.
  - `refresh-pins.sh postgresql` checked the same-host `.sha256`. It also checked that the tarball was made from the commit GitHub's mirror tag `REL_18_7` names, and that it holds the tag's tree file for file.
  - `build.sh` refuses any tarball whose embedded commit (`git get-tar-commit-id`) is not `f5c41f6681c910b3f69951bf6fb97c6d74605d25`.
- **libedit2 and libedit-dev 3.1-20230828-1build1, libbsd0 0.12.1-1build1.1, libmd0 1.1.0-2build1.1:** the `.deb` files from `archive.ubuntu.com`. Their hashes were checked by hand against the `Packages` index under the signed `InRelease`. The pins record signature `none`, as libaio's does.
  - `libbsd0` and `libmd0` are `noble-updates` builds. When Ubuntu supersedes them they may leave the pool, and the fetch then fails closed until they are pinned again.
- **patchelf 0.19.3:** the pin the PHP stacks use, built here into the work folder. It is a build tool and is not shipped.

To move to a new 18.x patch:

1. Run `build/php/refresh-pins.sh postgresql <X.Y>`.
2. Update `PG_COMMIT` in `build.sh` to the commit the refresh printed.
3. Write what `ck-release version next postgresql` prints into `build/postgresql/version` (for a new upstream, write its number there first).

A changed package always gets a new version. New Ubuntu package versions change the `LIBEDIT_VERSION`, `LIBBSD_VERSION` and `LIBMD_VERSION` constants with their pins.

## Licence

The archive's catalog licence is the SPDX expression `build.sh` passes to `ck-release pack`:

`PostgreSQL AND BSD-3-Clause AND BSD-2-Clause AND ISC AND MIT AND Beerware AND LicenseRef-Public-Domain`

It covers PostgreSQL itself and the bundled libedit, libbsd and libmd, as their packages' copyright files state, which are in `licenses/`.

PostgreSQL's source also carries code under other permissive notices: Henry Spencer's regex package (with Tcl's notice; `licenses/postgresql/regex-COPYRIGHT`), the Ryu float printing code, and BSD-licensed files in `src/port` and `src/common`; `build.sh` collects those files' header notices into `licenses/postgresql/port-common-NOTICES`. The time zone data is in the public domain.

**The owner confirms this expression against the built tree before the first `./release.sh postgresql`.** The catalog licence is signed, and a release cannot be changed afterwards. The field allows at most 128 bytes.

## glibc floor

The audit prints the newest glibc symbol version any file needs. The bundled `libedit.so.2` and `libbsd.so.0` already need 2.38. CI's `ubuntu-24.04` build (glibc 2.39) is authoritative. A local build on a newer glibc reports a higher floor and is a test candidate only.

## Owner release sequence

1. On green `main`, write `catalog/notes/postgresql-<version>.txt` (rules in `catalog/notes/README.md`). Publish the app that knows PostgreSQL first: an older app would show a row it cannot run, and `ck-release sign` refuses the first catalog that lists `postgresql` without that app entry.
2. Run `./release.sh postgresql`. It checks CI, then:
   - dispatches the clean `PostgreSQL build` (Linux x86_64, with the contract), waits for it and verifies the candidate's release set;
   - dispatches `PostgreSQL publish` and waits for it (D27);
   - prepares the catalog payload with the notes, then signs and uploads it with the default key A (D28);
   - runs the catalog check, then commits and pushes the two catalog files and `RELEASES.md`.

   `--build-only` stops at the checked candidate. The PostgreSQL archive is attested against `postgresql-publish.yml`.

**The name is permanent:** the first published `postgresql-*` release fixes the catalog name, tag prefix and data folder.
