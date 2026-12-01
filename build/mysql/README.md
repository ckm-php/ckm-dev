# MySQL runtime build

`MySQL build` builds Linux x86_64 from pinned sources (D26: Linux only until the first Linux app release; macOS and Windows packaging is out of scope for v1). It repacks Oracle's minimal generic glibc2.28 tarball as our tar.gz — no Oracle bytes are rebuilt — after verifying it three ways: the pin's SHA-256 and size, the detached signature against MySQL Release Engineering's pinned key, and the MD5 Oracle publishes. It bundles the pinned `libaio.so.1` (Ubuntu 24.04's t64 rename dropped the plain soname), audits that every other dynamic dependency resolves from the tree's own `lib/private`, and installs and runs the packed archive in a temporary profile. The CI contract checks the real server: one-time `--initialize-insecure`, the fixed loopback port, a real `SELECT 1` through the runtime's own client as the empty loopback root, a protected shutdown through the socket with no credentials, a restart proving the datadir persisted, and an uninstall that keeps the databases. It does not publish anything.

The app ships no MySQL binary. On Linux, the signed catalog supplies `ck install mysql <version>`. If another version is already selected, the install leaves it selected. With the supervisor stopped, `ck update mysql <version>` installs and selects a newer version, `ck use mysql <version>` selects an installed version offline, and `ck uninstall mysql <version>` removes an installed version. Switch to a different version first if uninstalling the selected one with another installed. The datadir lives outside `runtimes/`, so updates and uninstalls never touch the databases.

## Pin provenance

`catalog/sources.lock.json` records the SHA-256, size, and license for both inputs. CI checks size and SHA-256 before extracting; it never refreshes the pins.

- **MySQL 8.4.13.1 minimal:** the detached signature from `dev.mysql.com` verified with MySQL Release Engineering's [2023 key](https://repo.mysql.com/RPM-GPG-KEY-mysql-2023), fingerprint `BCA43417C3B485DD128EC6D4B7B3B788A8D3785C`, cross-checked with the MD5 `3cddbb125559af4e109c3203cc9e549c` Oracle publishes on the download page. The tarball comes from `cdn.mysql.com`, the signature from `dev.mysql.com`, the key from `repo.mysql.com`.
- **libaio 0.3.113:** the `.deb` from `deb.debian.org`, SHA-256 `d1476e4beab3d85f8a7d31de94c27472711ed3ef399ce70708e24b259426125b`. Ubuntu 24.04 renamed the runtime library `libaio.so.1` to `libaio.so.1t64`; the bundled copy restores the soname MySQL's binary links.

For a future refresh, verify the detached signature with a temporary GnuPG home and check `VALIDSIG` against the pinned fingerprint before running `ck-release lock set`. Update `build/mysql/version` for a new package version (four dotted numbers, `8.4.13.1-ck1` is the refresh of `8.4.13`); a changed package always gets a new build revision or upstream version.

## Owner release sequence

1. On green `main`, run `catalog/release.sh auto mysql`. It checks CI, dispatches the clean `MySQL build` (Linux x86_64, the real-server contract included), verifies the candidate's release set, dispatches `MySQL publish`, and stops for your approval of the `release` environment. Review the printed hashes, approve in GitHub, and run the same command again.
2. The conductor then prepares the whole-catalog payload (every currently listed release plus the new MySQL one, each archive attested against its own publish workflow) and prints the sign block: offline `ck-release sign` with `--previous`, then `gh release upload --clobber`. Sign and upload in your own terminal, then run the same command again.
3. The conductor dispatches `Catalog check · mode=run` and prints the data-only commit line for the two catalog files. PHP archives attest against `php-publish.yml`; Nginx archives against `nginx-publish.yml`; the MySQL archive against `mysql-publish.yml`. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.
