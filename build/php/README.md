# PHP build pipeline

ck-dev builds its own PHP for macOS and Linux (D7, D14). This folder holds the build scripts. They run in GitHub Actions on `ubuntu-24.04` (glibc 2.39 for new Linux builds) and `macos-15` (deployment target 12.0). The release substrate understands official Windows NTS ZIPs, but the Windows build, install and FastCGI contract are not enabled in the planner yet.

This file is the contract between the scripts, `crates/ck-release` and the app. Everything under [Frozen interfaces](#frozen-interfaces) changes only through a plan.

## Rules for the scripts

- Bash 3.2 features only (macOS ships 3.2). No associative arrays, `mapfile`, namerefs or `${var,,}`. Arguments are kept in arrays and expanded as `"${args[@]}"`. An array that may be empty is expanded as `${args[@]+"${args[@]}"}`, because bash before 4.4 fails on it under `set -u`.
- Every script sources `lib/common.sh` first. It sets `set -euo pipefail` and `umask 022`.
- No `sudo` anywhere. The workflow creates the build root on the CI runner. Nothing creates it on a developer's machine.
- Every download is pinned in `catalog/sources.lock.json` and checked against its SHA256 before use. A mismatch deletes the file and fails. The build never refreshes a pin. Pin refresh may use only the hosts in `ck-release`'s exact allow-list. The extra build-only hosts approved 2026-11-28 (`downloads.php.net`, `git.almalinux.org`, `repo.almalinux.org`, `security.ubuntu.com`, `archive.ubuntu.com`) and 2026-12-30 (`nodejs.org`, `ftp.postgresql.org`) are for CI and review; the app still downloads runtime assets only from verified GitHub Releases.
- Compilers and tools run in the hermetic environment (`ck_hermetic_env`). Its `PATH` is the stack's `bin/` plus `/usr/bin:/bin:/usr/sbin:/sbin`, never `/usr/local` or Homebrew. `pkg-config` lookups use `PKG_CONFIG_LIBDIR` only, never `PKG_CONFIG_PATH`. The one exception is the autoconf that `phpize` runs (see [Out-of-tree extensions](#out-of-tree-extensions)), named by absolute path for `phpize` only.

## Library stacks

Every library PHP links is built from pinned source, as a shared library, into one prefix per stack. Everything that links libssl uses the same libssl.

| Stack     | PHP lines   | OpenSSL |
| --------- | ----------- | ------- |
| `legacy`  | 7.4 and 8.0 | 1.1.1   |
| `current` | 8.1 and up  | 3       |

`catalog/php-lines.json` gives each line its stack. For a library whose two stacks need different versions, it names a version series per stack (`"openssl": "1.1.1"`), and the lock holds one pin in each series. Every other library has a single pin that both stacks share. `ck-release lock export --stack <stack>` prints the stack's pins, one per library: every pin except `php`, `php-patches` and `php-backport`, so it includes the build tools and the CA bundle, and on macOS also `patchelf`. Recipes pick the entries they need by name.

Publishable lines are 8.0 to 8.5 (D49). 8.3, 8.4 and 8.5 build from the php.net source alone. 8.0, 8.1 and 8.2 build from the php.net source plus security backports ([End-of-life lines](#end-of-life-lines)). PHP 7.4 is only in the smoke matrix (`ci_only: true`); its existing immutable release is untouched. The 8.6 line is not planned yet.

The build tools `pkgconf` and `patchelf` (Linux) are built from pins into each stack's `bin/`. They are never shipped.

libpq, PostgreSQL's client library for the `pgsql` and `pdo_pgsql` extensions, is built from the `postgresql` pin (the same source as the PostgreSQL runtime) by `deps/libpq.sh`: only `src/interfaces/libpq`, the headers its users include and `pg_config`, against the stack's OpenSSL and zlib, with no ICU, readline, GSSAPI, LDAP, NLS or libcurl. PostgreSQL 18 needs OpenSSL 1.1.1 or later, so it builds in both stacks. Its stamp, source folder and saved licence keep the pin's name (`ck_stack_builds` maps the pin to the recipe). The one path libpq compiles in, the `pg_service.conf` folder (`SYSCONFDIR`), is `<null>/postgresql`. `pg_config` stays in the stack's `bin/` for PHP's configure, which gets the stack's prefix (`--with-pgsql=shared,<prefix>`, `--with-pdo-pgsql=shared,<prefix>`) and so never searches the system for another `pg_config`; it is never shipped. Only an archive whose `lib/` holds libpq (8.0 and newer) lists it in `licenses/postgresql/` and `ck-runtime.json`; that folder holds `COPYRIGHT`, a `NOTICE` and `port-and-common-NOTICES`, the licence comments of the `src/port` and `src/common` files with terms of their own. PostgreSQL's configure needs `bison` and `flex` (its release tarball ships no generated parsers), which the Linux `deps` job installs.

## End-of-life lines

Each line's `security_until` in `catalog/php-lines.json` is the last day of php.net's security support (php.net's supported-versions and end-of-life pages, read 2026-12-28): 7.4 2022-11-28, 8.0 2023-11-26, 8.1 2025-12-31, 8.2 2026-12-31, 8.3 2027-12-31, 8.4 2028-12-31, 8.5 2029-12-31. Once that day has passed, a line that is not CI-only needs a `patches` entry before it is released: `ck-release version next php <line>` and `version check php <version>` refuse it, and `lock check` prints a warning. `lock check --release <line>...` fails on it instead, and `php-publish.yml`'s `prepare` job runs that for the lines it publishes. Reading the manifest never looks at the clock, so `lock check`, `lock line` and the build give the same answer on any day.

- **Source of the backports:** Remi Collet's `php-src-security` on `github.com` (`"patches": {"source": "remi-php-src-security", "branch": ...}`). Each branch is the official branch plus security backports only, and keeps the official version string (8.0.30, 8.1.34).
- **One source of truth for the commit:** the line's `php-patches` pin in `catalog/sources.lock.json`. The manifest names only the branch, `PHP-<line>-security-backports`, or `null` while Remi has no branch for the line (8.2 today: 8.2.37 is php.net's newest, so it has no patch and no pin).
- **The patch:** `refresh-pins.sh php-patches <line>` writes `patches/<line>/0000-security.patch` and the pin together, the patch first; when `lock set` fails, the previous patch is put back (`patches/README.md`). The pin records the patch's SHA256 (`patch_sha256`). The owner reviews the pinned commit, the patch's file list and the lock diff.
- **The tag-commit check:** the refresh compares the branch with the php.net release through the `php-<version>` tag's archive, and first checks that the archive was made from the commit the tag names on the official php-src repository (`git ls-remote`, an annotated tag peeled to its commit). Any difference stops the refresh.
- **A fix no upstream branch carries:** `refresh-pins.sh php-backport <line> --url <commit URL> --id <CVE or GHSA>` writes `patches/<line>/0001-<id>.patch` and its `php-backport <X.Y.Z>+<id>` pin together, from one file of AlmaLinux's `rpms/php` at a reviewed commit, after applying the line's whole stack to the pinned tarball; `--remove <id>` takes both out (`patches/README.md`). `php-patches` counts such an id as present and applies the backports again on its new patch.
- **`refresh-pins.sh php-patches-head <line>`** is read-only: it prints the head of Remi's branch for the line, or an empty line when there is none. It needs `git` and writes nothing. `release.sh` reads it before a PHP job and refuses a stale pin unless the owner gives `--allow-stale-backports "<reason>"`.
- **Build rules (`php.sh`):**
  - `ck-release lock line` refuses a line whose manifest names a branch while the lock has no `php-patches` pin for it, so such a line never builds from the bare source.
  - The security patch must be there exactly when the pin is, with the SHA256 the pin records (`security_patch_sha256` in `lock line`), and each `0001-<id>.patch` exactly when its `php-backport` pin is, with that pin's SHA256 (`backport` in `lock line`). Other bytes stop the build before `patch` runs (`lib/patches.sh`, shared with the refresh).
  - Patches apply in name order with no fuzz, and `main/php_version.h` must still name the pinned version afterwards.
  - The tarball's generated files are not in the patch, so the build regenerates what a patched source needs:
    - a lexer (`.re`, or Zend's `.l` scanners, which re2c reads) needs `re2c` on the PATH;
    - a parser (`.y`) needs `bison`;
    - `configure.ac` or an `.m4` file reruns `./buildconf --force` with `autoconf`.
  - After configure, the build stops if configure turned a needed generator off. PHP sets `RE2C` or `YACC` to `exit 0;` when the tool is missing or too old, and the build would otherwise compile the stale generated file.
  - The Linux runner installs `re2c` and `bison` with `autoconf`. macOS has no re2c, so a patched line that touches a lexer stops there with that error. macOS is not released (D37).
- **In the archive:** `ck-runtime.json` records `security_until`, each patch's name and SHA256 (`patch_files`), `security_backports` (source, repository, branch, commit, patch and its SHA256, and the notice's path, or `null`), and `regenerated` (the first `--version` line of re2c, bison and autoconf when the patches made the build run them, else `null`; the build log prints the same lines). `licenses/php-security-backports/NOTICE` names the repository, branch and commit; the backports are PHP's own code under `licenses/php/LICENSE`. The audit requires the notice exactly when `security_backports` is not `null`. Single CVE fixes from AlmaLinux's package (`php-backport` pins) are listed in `cve_backports` (each id, its `0001-<id>.patch` and SHA256, or `[]`) and named in `licenses/php-cve-backports/NOTICE`, which the audit requires exactly when that list is not empty. The app ignores these keys.
- **Not yet:** a patched OpenSSL 1.1.1 for 8.0's legacy stack, and macOS or Windows releases.

## Out-of-tree extensions

Some default extensions are not in PHP's source. `pecl.sh` builds them after the PHP stage and before relocation, against the PHP just installed in `prefix/`, and `make install` puts each `.so` in the prefix's extension folder. Relocation then copies it with PHP's own, so the exact `ext/` match, the audit, the smoke runs and T4 treat it like any other shared extension. In `php.sh`, `ck_php_ext_flag` knows these names as shared-only and prints no configure flag for them.

| Extension | Source         | Licence  | Configure                                                                             |
| --------- | -------------- | -------- | ------------------------------------------------------------------------------------- |
| `redis`   | phpredis 6.4.0 | PHP-3.01 | `--enable-redis` (session and JSON support on; igbinary, msgpack, lzf, zstd, lz4 off) |

- **Provenance:** the source is a pin in `catalog/sources.lock.json` (`lock export --stack` lists it), fetched and checked by SHA256 like every input. phpredis publishes no signature or checksum file, so the pin is GitHub's tag archive with `signature: none` (`keys/README.md`). The commit the archive was cut from is recorded in `ck_pecl_commit` and checked with `git get-tar-commit-id` before the archive is unpacked; a new pin needs its commit recorded in the same change.
- **Build:** `phpize`, then `./configure --with-php-config=<prefix>/bin/php-config <flag>`, `make` and `make install`, with the PHP stage's `CFLAGS` and `LDFLAGS`. The source is unpacked fresh under `php/<line>/pecl/`, inside the build root, so `-ffile-prefix-map` keeps its path out of the `.so`.
- **autoconf:** `phpize` needs `autoconf` and `autoheader`. On Linux the PHP job installs the `autoconf` package (which brings `m4`), and `pecl.sh` passes `/usr/bin/autoconf` and `/usr/bin/autoheader` to `phpize` through `PHP_AUTOCONF` and `PHP_AUTOHEADER`; it fails with a clear message when they are missing. On macOS it uses Homebrew's in `/opt/homebrew/bin`, for `phpize` only. That path is untested while macOS builds are paused (D26).
- **In the archive:** the source's `LICENSE` is in `licenses/<source>/LICENSE`, and `ck-runtime.json` lists each one in `extension_sources` (`extension`, `name`, `version`, `license`, `source_sha256`, `commit`). The app ignores that key.
- An extension is built only when the line's `default` or `optional` class names it. The class decides whether it is on, and a user can switch it off per line like any other default extension.

## Build root layout

The build root is fixed: `/opt/ck-dev-build`. Only root can create it on a user's machine, so no path baked into a binary can point to a folder a user controls. It cannot be overridden. The download cache can be, with `CK_CACHE_DIR`, for local self-tests.

```text
/opt/ck-dev-build/
  cache/<name>-<version>/<file>   verified downloads, one folder per pin
  src/<stack>/<name>-<version>/   unpacked library sources
  deps/<stack>/                   the stack's install prefix:
    bin/                            pkgconf, patchelf and library tools
    include/
    lib/                            shared libraries
    lib/pkgconfig/
    share/
  php/<line>/
    src/                          unpacked PHP source tree
    prefix/                       PHP's --prefix (`make install` writes here)
    pecl/<name>-<version>/        unpacked out-of-tree extension sources
    root/                         the relocated archive tree that `pack` packs
  out/                            archives and their descriptors
```

`<file>` is the last segment of the pin's URL (the eighth field of `lock export`). Stages: `deps` (library stacks), `php` (configure, make, install into `prefix/`), `pecl` (out-of-tree extensions into `prefix/`), `relocate` (copy into `root/`, fix library paths, sign on macOS), `audit` (static checks) and `smoke` (run tests).

## Archive layout

One archive per PHP version, OS and CPU, named `php-<version>-<os>-<cpu>.tar.gz` on Linux and macOS, or `.zip` on Windows; for example `php-8.5.13-ck1-linux-x86_64.tar.gz`. A Unix archive unpacks as is into `runtimes/php/<version>/`, with no wrapping folder and no links. The release substrate checks the right suffix and descriptor format for every OS, but no Windows line is eligible to build or ship yet.

```text
bin/php  bin/php-fpm  bin/php-cgi
ext/<name>.so            shared extensions, in one flat folder
lib/<soname>             bundled libraries, under their soname, no symlinks
etc/php.ini-development  etc/php.ini-production  etc/ssl/cert.pem
licenses/<component>/    the licence and notice of PHP and of each library;
                         licenses/php/ also holds README.REDIST.BINS, and
                         licenses/php-security-backports/NOTICE an
                         end-of-life line's backport source
ck-runtime.json          version, line, build, OS, CPU, thread safety,
                         module API, security end date, patches and their
                         source, regenerating tools, extension classes, each
                         library's version and SHA256, each out-of-tree
                         extension's source, baseline, toolchain, runner image
```

- **Version:** `<php version>-<build>`, where `build` is the line's string in `catalog/php-lines.json`: `ck<N>` (`8.5.12-ck1`) or a date and a number, `YYYYMMDD-NN` (UTC; `8.5.13-20261228-01`). A rebuild of the same PHP takes a new dated build. A version folder is never overwritten.
- **Thread safety:** NTS only.
- **Linux:** `DT_RPATH` is `$ORIGIN/../lib` for `bin/` and `ext/`, and `$ORIGIN` for `lib/`. The only system libraries allowed are the glibc family, `libstdc++.so.6` and `libgcc_s.so.1`. PHP's bundled crypt is forced, so `libcrypt.so.1` is never linked.
- **macOS:** `@rpath` install names with `@loader_path/../lib`, then an ad-hoc `codesign`. Only an explicit allow-list of `/usr/lib` libraries and system frameworks may be linked.
- **Built-in extensions:** `php -n -m` lists exactly the line's `builtin` class, lower-cased, with `opcache` for `Zend OPcache`. The smoke stage checks it.
- **Runner image:** `ck-runtime.json`'s `runner` is `<ImageOS>/<ImageVersion>` from the GitHub runner's variables, or `unknown` outside one.
- **Build date:** the PHP stage sets `SOURCE_DATE_EPOCH` to the mtime of the pinned source's `main/php_version.h`, so a rebuild of the same pin bakes the same date. The library builds do not set it yet.
- **Packing:** `ck-release pack` writes every folder and regular file sorted by path, with mtime 0, uid and gid 0, empty owner names, and mode 0755 (folders and executables) or 0644. It refuses links, special files and any name `ck_core::extract` would refuse. It runs on Linux and macOS only.

## Relocation contract

Nothing about the install location is baked in. The app (M3) passes it at run time, and the smoke test passes exactly these:

| Setting                         | How it is passed                                                    |
| ------------------------------- | ------------------------------------------------------------------- |
| The ini file                    | `-c <ini>` or `PHPRC`                                               |
| The ini scan folder             | `PHP_INI_SCAN_DIR`                                                  |
| The extension folder            | `extension_dir=<root>/ext` in the ini                               |
| FPM prefix, pid, log and socket | `php-fpm -p <dir> -y <conf> -c <ini> -F`                            |
| CA bundle                       | `openssl.cafile` and `curl.cainfo` set to `<root>/etc/ssl/cert.pem` |
| `include_path`                  | `include_path="."`; no PEAR, `php-config`, `phpize` or headers ship |

**Baked paths.** The defaults read at every start point into a null folder that no account can create, so opening anything there gives `ENOENT`: `/proc/ck-dev-none` on Linux, `/System/ck-dev-none` on macOS (`ck_platform_null_dir`). They are OpenSSL's config folder (`<null>/ssl`, so no `openssl.cnf` is read) and PHP's ini path and scan folder (`<null>/php`, `<null>/php.d`). libpq's `pg_service.conf` folder, read only when a connection names a service, is `<null>/postgresql`. The audit requires these strings in `libcrypto` and `bin/php`. Under `/opt` it allows only these build-root strings, each matched whole, which are read only on demand, only when a setting above is missing, or never:

- `/opt/ck-dev-build/`, from `-ffile-prefix-map`
- `deps/<stack>` itself, only in `bin/php`, `bin/php-cgi` and `bin/php-fpm`, from the configure line's `--with-pgsql` and `--with-pdo-pgsql` (never read)
- `deps/<stack>/`: `lib/engines-<n>`, `lib/ossl-modules`, `etc/xml/catalog`, `bin/pkgconf`, `lib/pkgconfig`, `share/pkgconfig`, `include`
- `php/<line>/prefix`, and under it `bin`, `sbin`, `etc`, `var`, `lib/php`, `lib/php/extensions/no-debug-non-zts-<api>`, `php/man`, `share/php`

Every other string under `/opt` fails, as do home, temporary, `/usr/local` and `/nix/store` paths (except libmagic's text in `ext/fileinfo.so`). `tests/audit-selftest.sh` tests these rules. The audit also checks hardening. On Linux every ELF file needs `GNU_RELRO` and a non-executable `GNU_STACK`, and each `bin/` file must be a PIE. On macOS each `bin/` file must carry the `PIE` flag.

## Workflows

- **`php-build.yml` ("PHP build")** builds, audits, smoke-tests and packs each line on each OS. It then runs the contract install on a fresh runner and lays out the release set and an unsigned payload. Nothing is published. Its jobs:
  - **`plan`** calls `plan-matrix.sh` and uploads the `build-info` artifact (`build-info.json`: `commit`, `run_id`, `run_attempt`, `workflow`, `event`, `ref`, `clean`, the normalized `lines` and `oses`, and `publishable`). The planner reads eligibility and stacks from `catalog/php-lines.json`, and combines the source pin in `catalog/sources.lock.json` with the line's `build` to get each expected release version. Only the planner's static OS/arch/runner combinations can run.
  - **`lint`** runs shellcheck, `bash -n` and the self-tests below.
  - **`tool`, `deps`, `php` and `contract`** build `ck-release`, the library stacks, PHP, and the contract install.
  - **`payload`** merges the `php-*` artifacts into one flat folder, runs `release-set.sh` and `ck-release payload build` (sequence 1, 90 days). A publishable run replays its planned `lines` and `oses` with `--scope`; a test run uses the full `push` policy with `--allow-partial`. `release-set.sh` derives expected tags and platforms from `plan-matrix.sh` in both cases. It uploads the `release-set` and `catalog-payload-candidate` artifacts.
- **Clean mode.** A dispatch with `clean=true` is the only run that can feed publishing (D25):
  - It needs every active platform (`catalog/platforms.json`, D37; Linux today) for every selected line, uses no OS outside the switch, and all selected lines must share the requested OS scope. Any publishable line can be selected; the candidate is `lines='8.5'`, `oses='linux'` (the first signing candidate was built for `linux macos`). PHP 7.4 stays in smoke coverage only. An end-of-life line whose manifest names a security branch builds, clean or not, only with its `php-patches` pin and patch.
  - It restores and saves no `actions/cache` and no `rust-cache` in any job.
  - It records `clean: true`, the normalized `lines` and `oses`, and `publishable: true` in `build-info`.
  - It runs in a concurrency group of its own and is never cancelled.

  Pushes and pull requests smoke all configured line/platform pairs. Non-clean dispatches may select a subset using the `lines` and `oses` filters. Test runs may use the caches. The run's artifacts (`build-info`, archives, `release-set`) are kept 7 days.

- **`php-publish.yml` ("PHP publish")** publishes one clean candidate. It runs on dispatch only, with `run_id` and `commit` inputs.
  - **`prepare`** (read-only) runs `release-check.sh`, replays the recorded scope through `plan-matrix.sh`, then runs `release-set.sh --scope`, `payload build` and `assets verify` on the candidate's `release-set`. It also checks each tag against the manifest's version and that no release or tag exists yet.
  - **`publish`** needs the owner's approval in the `release` environment, and refuses unless that environment holds the variable `RELEASE_GATE=armed`. It attests the archives, then `release-drafts.sh` creates and tracks each draft by ID, uploads and compares the files, and publishes each checked draft. The tags are created last. After a failure it reports leftover drafts without deleting releases.
- **`catalog-check.yml` ("Catalog check")** runs `crates/ck-net/tests/published.rs` against what is published, on the active OSes (`windows=true` by hand adds Windows).

The owner's steps around these workflows are in `catalog/README.md`.

### Before enabling a different release scope

- **Release set and payload:** Done for mixed Unix lines and the Windows ZIP substrate: `release-set.sh` takes expected tags and platforms from `plan-matrix.sh`, either the all-publishable `release` plan or the clean dispatch's recorded `--scope`, and compares the entire set (missing and extra versions). It accepts `.tar.gz` on Unix and `.zip` on Windows. `ck-release payload build` and `assets verify` use each descriptor's format and keep the descriptor, size, hash and SHA256SUMS checks. A new OS still needs a planner platform entry and its own build path.
- **Publish:** The publish workflow carries the checked set's tags and scope through preparation, approval and upload; the tags come from the scoped release set and are checked against that same scoped planner result. It still attests only `*.tar.gz`; generalize that line and add a Windows install/CLI/FastCGI contract before publishing Windows. Recompute expectations from the candidate commit and keep the clean-run, immutable-tag, owner-approval and post-upload gates. Do not change an existing release to add a platform; use a new build.
- **Catalog smoke:** Check actual catalog entries against the release-specific expected platforms, not the latest build matrix applied retroactively to older immutable releases. Replace the Windows fetch-only fallback with an install and CLI/FastCGI smoke once a signed release actually includes Windows. Keep catalog signing offline.
- **New PHP lines:** Before publication, recheck the line's `security_until` and, for an end-of-life line, refresh its backports (`refresh-pins.sh php-patches <line>`). 8.0 to 8.4 and 8.5's refresh are released together with the next app release (owner, 2026-12-28). 7.4 stays CI-only.

## Self-tests

They run in the PHP build's `lint` job and in `/verify`, with no network:

| Script                            | Tests                                                                                                                                                                                                                                                                                                  |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `tests/version-selftest.sh`       | The release-version helper (`lib/version.sh`) against the shared fixture, and no copy of its patterns elsewhere in `build/` or the workflows                                                                                                                                                           |
| `tests/fetch-selftest.sh`         | `lib/fetch.sh`, the pin refresh checks, and `php.sh`'s patch steps (patch paths, the generators they need, the pin-patch pairing for `0000` and `0001-<id>`, the generator and version checks), the `php-backport` refresh and its effect on `php-patches`, with a stub `curl`, `git` and `ck-release` |
| `tests/audit-selftest.sh`         | The audit's string rules (`ck_audit_strings`, `ck_audit_null_dir`) on synthetic object files, and the backports notice (`ck_audit_backports`)                                                                                                                                                          |
| `tests/release-check-selftest.sh` | Run, scope and release-set checks, plus draft ID handling, asset verification and failure reporting through a fake GitHub API                                                                                                                                                                          |
| `tests/plan-matrix-selftest.sh`   | Matrix selection, normalized scope and publishable output, stacks (8.0 on `legacy`), release versions, static platform allow-list and refusal of incomplete clean candidates; a line with no pin yet gets a synthetic one in its copies                                                                |

## Frozen interfaces

### Tracked files

- **`catalog/sources.lock.json`:** `{"schema": 1, "entries": [...]}`. Each entry is `{name, version, url, sha256, size, license, signature}`, in that key order. Only `ck-release lock set` and `lock remove` write it, and `ck-release` refuses a file that is not byte for byte its canonical form (entries sorted by name, then version; two-space JSON; one trailing newline). Prettier ignores it.
  - `name`: `[a-z0-9][a-z0-9-]{0,31}`. The PHP source is `php`.
  - `version`: `ck-core`'s runtime version rule. A `php` version is `X.Y.Z`, and its line `X.Y` must be in `php-lines.json`, with at most one pin per line.
  - `url`: HTTPS, written in normal form, with no user, port, query or fragment. Its host is exactly one of `ck_release::lock::APPROVED_HOSTS`: `www.php.net`, `github.com`, `download.gnome.org`, `www.sqlite.org`, `curl.se`, `downloads.php.net`, `git.almalinux.org`, `repo.almalinux.org`, `security.ubuntu.com`, `archive.ubuntu.com`, `nginx.org`, `cdn.mysql.com`, `dev.mysql.com`, `repo.mysql.com`, `deb.debian.org`, `files.phpmyadmin.net`, `nodejs.org` or `ftp.postgresql.org`. Every host after `curl.se` is a build-only source for the build and the pin refresh; the app never downloads runtime assets from them. Its last segment is a safe file name: `[A-Za-z0-9][A-Za-z0-9._+-]*`, at most 128 bytes, no `..`.
  - `sha256`: 64 lower-case hex characters. `size`: 1 byte to 2 GiB.
  - `license`: SPDX, 1 to 128 bytes, no control characters.
  - `signature`: what the pin refresh checked upstream besides the hash: `gpg`, `minisig`, `sha256-file` or `none`.
  - `patch_sha256`: on a `php-patches` pin, and only there, where it is required: 64 lower-case hex characters, the SHA256 of the line's `0000-security.patch`. `lock set --patch-sha256` writes it.
  - A `php-backport` pin's version is `<X.Y.Z>+<id>`, the line's `php` version and a lower-case `cve-YYYY-NNNN` or `ghsa-xxxx-xxxx-xxxx`, at most one per line and id; its URL is `https://git.almalinux.org/rpms/php/raw/commit/<40 lower-case hex>/SOURCES/<file>.patch`; its `sha256` and `size` are the patch file's own. While a line has one, its `php` pin cannot move to another version. `lock remove <name> <version>` takes a pin out, and fails when it is not there.
  - A `node` pin's version is `X.Y.Z`, at most one per major; its URL is exactly `https://nodejs.org/dist/v<X.Y.Z>/node-v<X.Y.Z>-linux-x64.tar.gz`. `lock set` replaces the major's previous pin, and no stack lists it (`lock export --stack` leaves it out; each major's build picks its own pin from the full export).
  - No two entries share a name and version (versions compare ignoring case). Unknown fields are refused.
- **`catalog/php-lines.json`:** hand-edited, holds no pins. `{"schema": 1, "stacks": {<stack>: {<library>: <series>}}, "lines": [...]}`. Each line is `{line, stack, platforms, ci_only, build, license, security_until, patches?, extensions: {builtin, default, optional}}`.
  - `security_until` is the last day of php.net's security support, `YYYY-MM-DD`. Past it, a line that is not CI-only needs `patches` before a release; `lock check` only warns.
  - `patches`, when present, is `{"source": "remi-php-src-security", "branch": "PHP-<line>-security-backports" | null}`: where the line's backports come from. A `php-patches` pin is allowed only for a line with a branch, and such a line needs one to build. The commit is only in the pin.
  - `platforms` is the nonempty list of unique `<os>-<arch>` IDs eligible for that line, chosen from the planner's allow-list. `ci_only: true` allows test builds but not clean candidates.
  - `build` is a string, `ck<N>` or `YYYYMMDD-NN` (such as `"20261228-01"`). For a new dated build, take the date part of what `ck-release version next php <line>` prints. `license` is the catalog licence, PHP's own (`PHP-3.01`); library licences ship inside the archive.
  - Extension names are lower case, as configure and the `.so` files spell them. `builtin` is compiled in, `default` is shared and on, `optional` is shared and off. A name is in one class only.
  - A series matches a version that equals it, or starts with it followed by anything but a digit: `3.5` matches `3.5.9` but not `3.50.1`, and `1.1.1` matches `1.1.1w`.

### `ck-release` CLI

The tool is built from this repository and never shipped. Scripts call it through `ck_release`, which runs `$CK_RELEASE_BIN` (an absolute path set before the build). Exit codes: 0 ok, 1 any failure (one `ck-release: <message>` line on stderr), 2 usage. Data goes to stdout only.

```text
ck-release lock [--lock <file>] [--manifest <file>] check
ck-release lock [...] export [--stack <legacy|current> | --line <X.Y>]
ck-release lock [...] line <X.Y>
ck-release lock [...] set <name> <version> --url <url> --sha256 <hex> --size <bytes>
                          --license <spdx> --signature <gpg|minisig|sha256-file|none>
ck-release pack <root> --out <file.tar.gz> --descriptor <file.json>
                --name <name> --version <version> --os <linux|macos>
                --cpu <x86_64|aarch64> --license <spdx>
ck-release payload build [--base <envelope.json>] [--releases <dir>] [--sequence <n>]
                         --expires <rfc3339> --out <file.json> [--notes <dir>]
                         [--app <dir>] [--drop <name>-<version>]... [--drop-app]
ck-release notes check [<dir>]
ck-release assets verify --payload <file.json> [--base <envelope.json>]
                         [--releases <dir>] [--app <dir>]
ck-release version next <name> [<line>] [--catalog <payload.json>] [--lock <file>]
                        [--manifest <file>]
ck-release version check <name> <version> [--catalog <payload.json>] [--restore]
ck-release sign --payload <file.json> --key <file|-> --out <file.json>
                (--previous <envelope.json> | --first)
ck-release verify <envelope.json> [--payload <file.json>]
ck-release key check --key <file|->
```

- `--lock` and `--manifest` default to `catalog/sources.lock.json` and `catalog/php-lines.json` in the repository the tool was built from. Every `lock` command first loads and checks both files.
- `check` prints `ok: <n> pins, <m> PHP lines`. A lock that does not pin everything yet passes.
- `export` with `--stack` fails when a library the stack names a series for has no pin in it. With `--line` it fails when the line has no `php` pin.
- `set` adds or replaces the entry with that name and version, checks both files, then replaces the lock atomically. It prints nothing.
- `pack` requires the archive's file name to be `<name>-<version>-<os>-<cpu>.tar.gz`, and writes the descriptor.
- `payload build` reads `--releases`: one folder per runtime release, named by its tag `<name>-<version>` (D25), holding what `gh release download <tag> -D <dir>/<tag>` writes: the archives, their descriptors and `SHA256SUMS`, and nothing else. Archives are `<stem>.tar.gz` on Linux/macOS and `<stem>.zip` on Windows; each descriptor's `format` must agree with its OS. It measures each archive's SHA256 and size, which must equal its descriptor and `SHA256SUMS`, and writes the unsigned payload in `ck-core`'s catalog schema 1 as two-space JSON with a trailing newline (the canonical form). Each URL is `<prefix><name>-<version>/<file>`, where the prefix is the release download folder of `ck-core`'s compiled `CATALOG_URL` (`https://github.com/ckm-php/ckm-dev/releases/download/`), and must pass the app's download policy (HTTPS on `github.com`). The old `--descriptors <dir> --base-url <url>` form is gone.
- `payload build --app <dir>` (needs `--notes`) adds the app's signed `app` entry. `<dir>` is the app's release folder, outside `--releases`, named by its tag `v<X.Y.Z>` and holding exactly `ck-dev_<X.Y.Z>_amd64.deb` and a `SHA256SUMS` listing that deb, which its measured SHA256 must equal. The URL is `<prefix>v<X.Y.Z>/ck-dev_<X.Y.Z>_amd64.deb` with kind `deb`, and `ck-dev-<X.Y.Z>.txt` in the notes folder is required. In a full build, a later build carries the entry unchanged by passing the same `--app`; without it the entry is dropped. With `--base`, the entry is carried and `--app` names only a newer app release. A `v<X.Y.Z>` folder inside `--releases` is refused.
- With `--base` (the served envelope), `payload build` verifies it under the compiled keys, refuses an expired one, carries every other entry byte for byte, and takes the sequence from it (+ 1), so `--releases` holds only new releases and may be left out. `--drop` leaves out one base release, `--drop-app` the app entry; both need `--base`. It prints `sequence`, `carried` and `new` lines. A release the base already lists is refused.
- With `--base`, `assets verify` requires the sequence to be the base's + 1, treats an entry equal in every field as carried, refuses one that differs from the base's, and prints `ok: <m> artifacts match the release files, <c> carried from the base catalog (sequence <n>)`.
- `version next` prints the next dated version (php needs the line). `version check` refuses a version that is not newer than the catalog's of its line (not with `--restore`), or a dated one while the catalog offers no app 1.0.0 or newer and holds no dated runtime. `--catalog` defaults to `catalog/payload-v1.json`.
- `assets verify` needs `--app` exactly when the payload has an `app` entry, and checks that entry's deb by kind, size and SHA256.
- `assets verify` checks the format for each artifact's OS and that every artifact in the payload matches `<releases>/<name>-<version>/<file>` by size and SHA256. It prints `ok: <n> artifacts match the release files`.
- `sign` and `key check` refuse to run when `CI` or `GITHUB_ACTIONS` is set (to any value), before reading the key, and run on Linux and macOS only.
  - `--key -` reads the key from stdin: the unencrypted PKCS#8 PEM that `openssl pkey -in <encrypted key>` prints, so the tool never sees the passphrase and the decrypted key never touches the disk. It refuses stdin that is a terminal, so a key is never typed or pasted. `--key <file>` is for throwaway test keys: a regular file (not a link) owned by the current user, mode 0600, outside this repository.
  - The PEM must hold exactly one `PRIVATE KEY` block whose DER is the 16-byte Ed25519 prefix `302e020100300506032b657004220420` plus the 32-byte seed. Key material is never printed, and no error quotes it.
- `sign` refuses, and writes nothing, unless: the payload parses with `ck-core`'s schema and is in canonical form; every URL is exactly where `payload build` puts it (the app's deb only on its own `v<X.Y.Z>` release); the expiry is 7 to 100 days from now; every version is one the app can order; the first catalog with a dated runtime has an `app` entry of 1.0.0 or newer; the sequence is at least the compiled `MIN_SEQUENCE` (the app refuses a lower one as outdated); `--previous` verifies under the compiled keys and the new sequence is higher than its sequence, or with `--first` the output does not exist yet; and the new envelope verifies under the compiled `RELEASE_KEYS` and holds the same payload bytes. The write is atomic, and `--out` may be the `--previous` file.
- `sign` and `verify` print `key<TAB>value` lines: `key_id`, `sequence`, `expires` (RFC 3339), `runtimes` and `artifacts`, in that order. `verify` checks the envelope with the compiled keys only, then its payload, and refuses an expired one. With `--payload`, the signed bytes must equal that file byte for byte.
- `key check` prints `key<TAB>value` lines: `public_key` (64 lower-case hex, the line for `RELEASE_KEYS`), `key_id`, and `trust`, which is `compiled release key` or `not compiled in`. Both exit 0.
- The owner's commands for publishing and signing, in order, are in `catalog/README.md`.

### Release scripts

`plan-matrix.sh`, `release-set.sh` and `release-check.sh` are used by the workflows. The release scripts print a `ck-build:` error and exit 1 on any refusal; `release-set.sh` exits 2 on bad usage.

```text
plan-matrix.sh <push|pull_request|workflow_dispatch|release> [<lines> <oses> <true|false>]
release-set.sh [--allow-partial | --scope <lines> <oses>] <artifacts-dir> <out-dir>
release-set.sh [--allow-partial | --scope <lines> <oses>] --check <dir>
```

- **`plan-matrix.sh`** is the only reader of line and platform eligibility. It prints one JSON object with `tool`, `deps` and `php` matrices, the normalized `lines` and `oses`, and a `publishable` flag; it needs no network, build tools or build root. `push` and `pull_request` select all configured pairs. `workflow_dispatch` takes whitespace-delimited `lines` and `oses` filters plus a `true|false` clean flag; a clean dispatch is publishable. `release` selects every non-CI-only line on all its eligible platforms as an all-publishable planning mode, but publication uses the candidate's exact `--scope`. The static platform allow-list still has only Linux x86_64 on `ubuntu-24.04` and macOS aarch64 on `macos-15`; Windows waits for its own build path. A clean or release plan refuses CI-only lines, missing platforms, an OS the switch has not activated and a line whose OS scope differs from the others. A test (non-clean) dispatch may still pick `macos`. `build/platforms.sh` reads the switch and fails closed. Each PHP version comes from the lock pin and the line's `build`.

- **`release-set.sh`** builds the release set: one folder per tag, `php-<version>`, which `payload build --releases` reads and the publish workflow uploads.
  - **Input:** `<artifacts-dir>` is flat. It holds the run's `php-<os>-<X.Y>` artifacts merged into one folder (`download-artifact` with `merge-multiple`), and only archives `php-<version>-<os>-<cpu>.tar.gz` (`.zip` for Windows) with their descriptors.
  - **Output:** `<out-dir>` must not exist. Each version's folder gets its archives, their descriptors and `SHA256SUMS`, which is byte for byte what `sha256sum` writes for the archives, in name order.
  - **Checks:** it then checks the result as `--check` does. Each folder must hold exactly the archive and descriptor of each expected platform plus `SHA256SUMS`. Each descriptor must name its archive, version and platform, and its SHA256 and size must equal the archive's.
  - **Policy:** the expected tags and platform sets come from `plan-matrix.sh`. A clean publish set uses `--scope <lines> <oses>` to replay the candidate's recorded selection; the default `release` plan covers every publishable line and is the all-lines planning mode. A scoped or release set must contain every expected version exactly, with no extras. `--allow-partial` switches to the full `push` policy and accepts fewer platforms for test builds only, including CI-only lines; it still refuses unknown versions and extra files. A publishable set never uses it.
- **`release-check.sh`** is the publish gate's run check. It takes no arguments and reads only its environment and two files, with no network.
  - **Inputs:** `RUN_JSON` (the REST API's `GET /repos/<repo>/actions/runs/<id>`), `BUILD_INFO` (the run's `build-info.json`), `RUN_ID`, `COMMIT`, `EXPECTED_WORKFLOW_PATH`, and the publish run's own `GITHUB_SHA`, `GITHUB_REF` and `GITHUB_REPOSITORY`.
  - **What it accepts:** the commit equals `GITHUB_SHA`, on `refs/heads/main`. The run is that id, of that workflow, in this repository with this repository as its head. It is a `workflow_dispatch` on `main` at that commit, `completed` with `success`. Its `build-info.json` holds exactly the keys `clean`, `commit`, `event`, `lines`, `oses`, `publishable`, `ref`, `run_attempt`, `run_id` and `workflow`, with `clean: true`, `publishable: true`, a well-formed scope and values that agree. The scope is then replayed through `plan-matrix.sh` before any files are checked.

### `lock export` lines

One line per entry, eight fields separated by a single tab, in this order. No field is empty or holds a tab or newline, so no quoting is needed.

```text
name  version  url  sha256  size  license  signature  file
```

Capture the output first, so a failed export stops the script. A process substitution (`done < <(...)`) would hide the exit status.

```bash
pins=$(ck_release lock export --stack current)
[ -n "$pins" ] || ck_die "no pins for stack current"
while IFS=$'\t' read -r name version url sha256 size license signature file; do
  ...
done <<<"$pins"
```

### `lock line` output

`key<TAB>value` lines in this order. List values are separated by single spaces and may be empty. Read it the same way: capture it, then loop over `<<<"$info"` with `IFS=$'\t' read -r key value`.

```text
line              8.1
php               8.1.34
version           8.1.34-20261228-01
build             20261228-01
stack             current
license           PHP-3.01
builtin           bcmath calendar core ...
default           curl exif fileinfo ...
optional          ftp shmop soap ...
security_until    2025-12-31
patch_source      remi-php-src-security
backports_repo    https://github.com/remicollet/php-src-security
backports_branch  PHP-8.1-security-backports
backports_commit  <the php-patches pin's 40-hex commit>
security_patch_sha256  <the pin's 64-hex SHA256 of 0000-security.patch>
backport          cve-2026-129474 <the php-backport pin's 64-hex SHA256>
```

`patch_source`, `backports_repo`, `backports_branch`, `backports_commit` and `security_patch_sha256` read `none` for a line that has no patch source, branch or pin. `backport` repeats once per `php-backport` pin of the line, sorted by id, and is absent when there is none. `lock line <line> --without-patches-pin` (for `refresh-pins.sh php-backport` only) also prints a line that names a branch but has no `php-patches` pin yet, with `none` for its commit and patch SHA256; the build never passes it.

### Descriptor

`pack` writes one per archive; `payload build` reads them from the downloaded releases. Unknown fields are refused. `os`, `cpu` and `format` take `ck-core`'s catalog values; `cpu` becomes the catalog's `arch`.

```json
{
  "schema": 1,
  "name": "php",
  "version": "8.5.12-ck1",
  "license": "PHP-3.01",
  "os": "linux",
  "cpu": "x86_64",
  "file": "php-8.5.12-ck1-linux-x86_64.tar.gz",
  "sha256": "<64 lower-case hex>",
  "size": 31457280,
  "format": "tar.gz"
}
```

`pack` writes only the Unix `.tar.gz` form. `payload build` and `assets verify` also accept a Windows descriptor whose `file` ends in `.zip` and whose `format` is `zip`, but no Windows line is built in this milestone.

| Function                      | Does                                                                                                                                                                                                                           |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ck_log <message...>`         | Prints `ck-build: <message>` to stderr                                                                                                                                                                                         |
| `ck_die <message...>`         | Prints `ck-build: error: <message>` to stderr and exits 1                                                                                                                                                                      |
| `ck_require_cmd <command...>` | Exits 1 unless every command is on `PATH`                                                                                                                                                                                      |
| `ck_run <argv...>`            | Prints the command, shell-quoted, to stderr, then runs it                                                                                                                                                                      |
| `ck_os`                       | Prints `linux` or `macos`                                                                                                                                                                                                      |
| `ck_cpu`                      | Prints `x86_64` or `aarch64`                                                                                                                                                                                                   |
| `ck_jobs`                     | Prints the job count: `CK_JOBS`, or the CPU count                                                                                                                                                                              |
| `ck_check_stack <stack>`      | Exits 1 unless `legacy` or `current`                                                                                                                                                                                           |
| `ck_check_line <line>`        | Exits 1 unless the line looks like `8.5`                                                                                                                                                                                       |
| `ck_build_root`               | Prints `/opt/ck-dev-build`                                                                                                                                                                                                     |
| `ck_cache_dir`                | Prints `CK_CACHE_DIR` (absolute) or `<root>/cache`                                                                                                                                                                             |
| `ck_deps_prefix <stack>`      | Prints `<root>/deps/<stack>`                                                                                                                                                                                                   |
| `ck_src_dir <stack>`          | Prints `<root>/src/<stack>`                                                                                                                                                                                                    |
| `ck_php_dir <line>`           | Prints `<root>/php/<line>`                                                                                                                                                                                                     |
| `ck_php_src_dir <line>`       | Prints `<root>/php/<line>/src`                                                                                                                                                                                                 |
| `ck_php_prefix <line>`        | Prints `<root>/php/<line>/prefix`                                                                                                                                                                                              |
| `ck_php_root <line>`          | Prints `<root>/php/<line>/root`                                                                                                                                                                                                |
| `ck_out_dir`                  | Prints `<root>/out`                                                                                                                                                                                                            |
| `ck_hermetic_env <stack>`     | Clears compiler, linker, loader and Homebrew variables, then exports `CK_STACK`, `CK_DEPS_PREFIX`, `PATH`, `PKG_CONFIG`, `PKG_CONFIG_LIBDIR`, `CPPFLAGS=-I<prefix>/include`, `LDFLAGS=-L<prefix>/lib`, `LC_ALL=C` and `TZ=UTC` |
| `ck_release <args...>`        | Runs `$CK_RELEASE_BIN`                                                                                                                                                                                                         |

Sourcing also defines the read-only `CK_BUILD_ROOT` and `CK_REPO_ROOT`. It creates no folder. Path helpers only print. Per-OS flags (compilers, rpath, deployment target) are added by `lib/platform-linux.sh` and `lib/platform-macos.sh` on top of `ck_hermetic_env`.

### `build.sh` stages

`/bin/bash build/php/build.sh <stage> <arg>`. Exit codes: 0 ok, 1 failure, 2 usage. `deps` and `php` need an absolute `CK_RELEASE_BIN` and a writable `/opt/ck-dev-build`. `audit` and `bare-root` need neither, so they run on a fresh runner.

| Stage                    | Does                                                                                                                                                                                                                             |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `deps <legacy\|current>` | Builds the stack into `<root>/deps/<stack>`. It also saves each library's licence files in `share/ck-licenses/<name>-<version>/`, which the cached prefix carries to the `php` stage.                                            |
| `php <X.Y>`              | Builds PHP for the line and its out-of-tree extensions, then relocates, audits, smoke-tests and packs it. Stdout holds only two lines: the archive path, then the descriptor path, both in `<root>/out`.                         |
| `audit <root>`           | The static audit (T6) of an unpacked root                                                                                                                                                                                        |
| `bare-root <archive>`    | T7. Linux verifies the runner has glibc 2.39, then runs the archive in a bare root holding only glibc, its iconv codecs and the allow-listed system libraries (`docker import`, no network). macOS runs it with Homebrew hidden. |

### `lib/fetch.sh`

| Function                                                 | Does                                                                                                                                                                                      |
| -------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ck_pins_load <lock export args...>`                     | Loads `ck-release lock export` output into `CK_PINS`. It does this once per process.                                                                                                      |
| `ck_pin <name>`                                          | Prints that name's single line from `CK_PINS`                                                                                                                                             |
| `ck_fetch <name> <version> <url> <sha256> <size> <file>` | Ensures `<cache>/<name>-<version>/<file>` exists and is verified (size, then SHA256), then prints its path. A mismatch deletes the file and fails, and it never downloads again silently. |
| `ck_unpack <archive> <dest>`                             | Unpacks a tarball into a new `dest`. It refuses absolute paths, `..`, more than one top-level entry, special files, and links that leave the tree.                                        |
| `ck_fetch_unpack <name> <parent>`                        | Runs `ck_pin`, then `ck_fetch`, then `ck_unpack` into `<parent>/<name>-<version>/`                                                                                                        |

### `lib/patches.sh`

The patch rules the build (`php.sh`) and the pin refresh share. Source it after `lib/fetch.sh`.

| Function                                                          | Does                                                                                                                                        |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `ck_php_patch_paths <patch>`                                      | Prints the paths a unified diff's headers name, sorted; dies on a hunk it cannot read                                                       |
| `ck_php_security_patch_check <dir> <commit\|none> <sha256\|none>` | Dies unless `0000-security.patch` is there exactly when the `php-patches` pin is, with the pin's SHA256                                     |
| `ck_php_backports_check <dir> <pins>`                             | Dies unless the `0001-*.patch` files are exactly the `php-backport` pins (`<id> <sha256>` lines), each a regular file with the pin's SHA256 |

### Platform and library recipes

- **`lib/platform-{linux,macos}.sh`:**
  - `ck_platform_env` exports the compilers and flags for that OS: `-O2 -fPIC`; on macOS also the 12.0 deployment target and `-headerpad_max_install_names`.
  - `ck_platform_shlib_ext` prints `so` or `dylib`.
  - `ck_platform_rpath <bin|ext|lib>` prints the rpath for each folder.
  - `ck_platform_null_dir` prints the null folder: `/proc/ck-dev-none` or `/System/ck-dev-none`.
  - `ck_platform_mtime <file>` prints a file's mtime in Unix seconds.
- **`deps/all.sh`:** `ck_deps_build <stack>` builds every library in order: pkgconf, patchelf (Linux only), zlib, openssl, libxml2, sqlite, oniguruma, libsodium, icu, curl, libpq (the `postgresql` pin).
- **`deps/<name>.sh`:** each defines `ck_dep_<name>`. It skips the build when the stamp `<prefix>/.stamps/<name>-<version>` already exists. `deps/libpq.sh` (`ck_dep_libpq`) builds the `postgresql` pin, and its stamp is `postgresql-<version>`.

### Keys

`keys/<component>.gpg` and `.fingerprints` hold the keyring and the allowed signers that `refresh-pins.sh` verifies against. `keys/<component>.unsigned` records why a component has no signature check (zlib: its key is on no approved host; Composer: its key is on no channel we could confirm). `keys/README.md` lists where each key came from.
