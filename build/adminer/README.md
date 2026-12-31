# Adminer runtime build

Adminer is the browser for CK Dev's PostgreSQL and Redis (Valkey); MySQL stays with phpMyAdmin. CK Dev repacks the source release of Adminer, `adminer-<version>.zip`, keeping upstream's bytes and adding its own entry file (D26: Linux only).

Why the source tree and not the single compiled `adminer-<version>.php`: the compiled file cannot load the release's Redis driver. Upstream's `plugins/drivers/README.md` says those driver sources work only with the development version, and PHP 8 rejects their signatures against the compiled classes.

**PHP 8.0 or newer is required.** The source tree needs it (`composer.json`: `"php": ">=8.0"`, which `build.sh` checks). Adminer runs on the newest installed PHP line, not a site's line. When no PHP 8.0 or newer is installed, the app refuses to install or open Adminer and says to install one first. The PHP build also needs the `pgsql` extension (or `pdo_pgsql`) and `session`.

## Archive

`build.sh` fetches and verifies the one pin and checks the zip's listing before it unpacks anything. Every member must sit under the one top folder, with no absolute path, backslash or `..`, and must be a folder or a regular file. It then unpacks only what Adminer runs from:

| Path                        | What                                                                                      |
| --------------------------- | ----------------------------------------------------------------------------------------- |
| `index.php`                 | CK Dev's entry ([`index.php`](index.php)), the only file the web server runs              |
| `adminer/`                  | upstream's `adminer/`, without the development helpers `designs.php` and `lang/README.md` |
| `plugins/drivers/redis.php` | upstream's Redis driver plugin                                                            |
| `licenses/adminer/LICENSE`  | upstream's one-line `LICENSE` ("Apache License 2.0 or GPL 2.0")                           |
| `licenses/adminer/CHANGES`  | what CK Dev changed ([`CHANGES`](CHANGES))                                                |

File modes become 0644 and 0755, because the zip mixes FAT and Unix modes. `build.sh` stops when upstream changes anything the entry relies on: the version in `adminer/include/version.inc.php`, the `adminer_object()` hook in `bootstrap.inc.php`, the bundled driver list and ids (MySQL's `server`, plus `pgsql`, `sqlite`, `mssql`, `oracle` and the plugin's `redis`), the PHP requirement, or the `LICENSE` line. `audit.sh` then checks the tree statically: only folders and regular files, no executable bit or ELF binary, exactly the top-level entries above, no PHP outside `adminer/` except the entry and the Redis driver, and only PHP, CSS, JavaScript and SVG inside `adminer/`. The tree is packed with `ck-release pack` (licence `Apache-2.0 OR GPL-2.0-only`).

No PHP runs on the build machine, so neither script runs Adminer.

## The entry

`index.php` uses Adminer's documented extension hook: a global `adminer_object()` that returns a subclass of `Adminer\Adminer`. Before upstream's code runs, it:

- **Allows one driver per request, and only ours.** Adminer takes its driver from the first query key that names one, and falls back to MySQL (`server`), which cannot be taken out of its list. So a request that names `server`, `sqlite`, `mssql` or `oracle`, names both `pgsql` and `redis`, or names one of them at any server but ours, gets a 403. A request with no driver key is the start page: it lists links to our databases and connects nowhere, and with `username=` it is refused.
- **Fixes the login.** A posted login must name `pgsql` or `redis`; its server is replaced with ours, its permanent-login flag is dropped, and its password is emptied unless PostgreSQL asks for one. The `adminer_permanent` cookie is ignored.
- **Refuses `?file=` and a PHP with `filter.default` set.** Only the compiled Adminer serves `?file=` (the source tree has no `compile_file()` for it), and with `filter.default` set Adminer rebuilds `$_GET`, `$_POST` and `$_COOKIE` from the raw request, which would undo these checks.
- **Reaches PostgreSQL over TCP only,** at `127.0.0.1:<port>`, in both modes. CK Dev's `pg_hba.conf` trusts `127.0.0.1` while no password is set and asks for it once one is, so the private socket is never needed or offered.

The subclass then:

- `credentials()`: our server for the request's driver (anything else is a 403), the username, and the typed password only for a PostgreSQL that asks for one.
- `login()`: runs only after the connection worked. Redis, and PostgreSQL without a password, are allowed; a PostgreSQL that asks for a password refuses an empty one (the server has already checked a typed one).
- `permanentLogin()` returns `''` and the form has no permanent-login box. `verifyVersion()` returns false. `csp()` drops `https://www.adminer.org` from upstream's policy, so `frame-src` becomes `'none'`.
- `loginForm()`: on the start page, the links. Otherwise a form fixed to the driver and server: for PostgreSQL a username (default `postgres`) and, in password mode, a password; for Redis only the Login button.

Logging in takes one click on the Login button, and stays that way. Adminer connects only once the session holds a login it took from a POST with its CSRF token (`auth.inc.php`). Logging in on a plain GET would let any web page send the browser to the open link: while PostgreSQL is down or asks for a password, each such visit counts as a failed login toward Adminer's lockout (30 failures per address, and every local client is `127.0.0.1`), and otherwise it logs the browser in without the user asking. Checked with real PHP 8.5, PostgreSQL 18.7 and Valkey 9.2.2.

### FastCGI parameters

The web server passes these on Adminer's server block. They are settings, not secrets.

| Parameter                | Value                                                       | When missing or malformed |
| ------------------------ | ----------------------------------------------------------- | ------------------------- |
| `CK_ADMINER_PG_PORT`     | PostgreSQL's TCP port on `127.0.0.1`, 1024 to 65535         | PostgreSQL is not offered |
| `CK_ADMINER_PG_PASSWORD` | `on` when PostgreSQL asks for a password on TCP, else `off` | PostgreSQL is not offered |
| `CK_ADMINER_REDIS_PORT`  | Valkey's port on `127.0.0.1`, 1024 to 65535                 | Redis is not offered      |

The host is always `127.0.0.1` (D20), so it is not a parameter.

### What the web server must do

- Pass **every** request that is not a static file to PHP-FPM with `SCRIPT_FILENAME` fixed to `<runtime>/index.php`, never one built from the URI. Upstream's `adminer/index.php` is a whole Adminer without these limits, and MySQL is its default.
- Serve `static/` from `<runtime>/adminer/static/`. Adminer links its CSS and JavaScript as `./static/…` relative to the page, so at `http://adminer.localhost:8900/` they are `/static/…`, and under a `/adminer/` prefix `/adminer/static/…`.
- Answer only its own host name and never be the default server of the port, so a page that rebinds another name to `127.0.0.1` cannot reach it.
- Run it under a PHP 8.0 or newer pool of its own whose session folder, `sys_temp_dir` and `upload_tmp_dir` are private to the user (0700), not just writable. A pool of its own, because PHP-FPM keeps `PHP_VALUE` and `PHP_ADMIN_VALUE` sent with one request in the worker for the next, which would be a site's. CK Dev adds an `[adminer]` pool to that line's FPM file, on the private socket `<data>/run/php-adminer.sock` (0600), with these folders in `<data>/web/adminer/`. Adminer keeps its failed-login counter (`adminer-invalid*`) in the temporary folder, and `include/coverage.inc.php`, which bootstrap always includes, unserializes `<temporary folder>/adminer.coverage` whenever Xdebug's coverage mode is on.

Open links (until the session holds a password, each answers **403** with the login form; that is Adminer's normal first visit, not a failure):

- PostgreSQL: `?pgsql=127.0.0.1:<port>&username=postgres`
- Redis: `?redis=127.0.0.1:<port>&username=`

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of the one input. `build.sh` checks the size and SHA-256 before it reads the file, and CI never refreshes the pin.

- **Adminer 6.3.4:** the GitHub release asset `https://github.com/vrana/adminer/releases/download/v6.3.4/adminer-6.3.4.zip`, SHA-256 `a8f6f85f82c86d682711d89754647a6c2c6c31b8596d70a7bb2d18e27bb72e2f`, 1,232,907 bytes. GitHub does not mark the release immutable.
- **No signature:** Adminer publishes no signature or checksum file, so `build/php/keys/adminer.unsigned` records why and the pin's `signature` is `none`. The SHA-256 is cross-checked by hand against the `digest` GitHub records for the release asset.

To refresh the pin:

1. Run `build/php/refresh-pins.sh adminer <version>` (it calls `ck-release lock set`).
2. Compare the recorded SHA-256 with the asset's `digest` in `https://api.github.com/repos/vrana/adminer/releases/tags/v<version>`.
3. Unpack the new zip in a scratch folder and review what `build.sh` reports, plus `adminer/include/adminer.inc.php` and `auth.inc.php` for changes to the hooks the entry overrides.
4. Update `CHANGES` and `version`. A changed package always gets a new version: write what `ck-release version next adminer` prints into `version` (for a new upstream, write its number there first).

## Licence

Adminer is Apache-2.0 or GPL-2.0, at the user's option; the catalog licence is `Apache-2.0 OR GPL-2.0-only`. The archive carries only upstream's one-line `LICENSE` and CK Dev's `CHANGES` (owner, 2026-12-31).

## Owner release sequence

1. On green `main`, write `catalog/notes/adminer-<version>.txt` (rules in `catalog/notes/README.md`). Publish the app that knows Adminer first (1.0.4; `build/deb/README.md`): `ck-release sign` refuses the first catalog that lists `adminer` unless it offers app 1.0.4 or newer.
2. Run `./release.sh adminer`. It checks CI, dispatches `Repack build` with `name=adminer`, waits for it and verifies the candidate's release set. It then dispatches `Repack publish` with the same name and waits for it (D27). Last, it prepares the catalog payload with the notes (`--full` measures every release again), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them. `--build-only` stops at the checked candidate.
3. CI runs only `build.sh` and its static audit. The contract test, `install::tests::adminer::adminer_candidate_logs_in_to_postgresql_and_valkey`, needs PHP, PostgreSQL, Valkey and Nginx archives as well, so it is run by hand against a candidate (`CK_ADMINER_ARCHIVE` and the other variables its comment names), never in the workflow.
4. Adminer archives attest against `repack-publish.yml`. The runtime name is bound by the build's run title and artifact name, the tag, the descriptor, `SHA256SUMS`, `assets verify` and the owner's signature. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.

**Permanent:** the name `adminer` and its signer `repack-publish.yml` cannot change after the first publish.
