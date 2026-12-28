# Composer runtime build

Composer is PHP's package manager. CK Dev runs it as `ck composer …`, on the PHP line of the project in the current folder, with the user's own Composer home (`ck_core::composer`). CK Dev repacks the official `composer.phar`; no Composer bytes are changed (D26: Linux only; `build/platforms.sh runtime composer`). It goes through the shared repack pair, `Repack build` and `Repack publish` (`.github/workflows/repack-build.yml` and `repack-publish.yml`, input `name=composer`).

`build.sh` fetches and verifies the pin. `audit.sh` checks the phar statically, without running it: a regular file whose first line is `#!/usr/bin/env php` and that holds the phar stub's `__HALT_COMPILER();`. The tree is `bin/composer.phar` (mode 0755) and `licenses/composer/LICENSE` (our tracked copy of upstream's MIT `LICENSE` at the `2.11.4` tag, [`LICENSE`](LICENSE)), packed with `ck-release pack` (licence `MIT`).

Composer is a tool, not a service, so the repack build has no contract step for it; the static audit is its only check before the release set. No PHP is built on the build machine, and nothing runs Composer there.

On Linux the signed catalog supplies `ck install composer` (no version: the newest in the catalog). An update installs the newer version and then removes the older ones; it never stops the engine.

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of the one input; `build.sh` checks the size and SHA-256 before it reads the file, and CI never refreshes the pin.

- **Composer 2.11.4:** the GitHub release asset `https://github.com/composer/composer/releases/download/2.11.4/composer.phar`, SHA-256 `564e8ef1c09f08d3e3244b652e61379ee5153a8ea014debce0490ac9f81ec8de`, 3,846,884 bytes. GitHub marks the release immutable.
- **No signature check:** each release carries `composer.phar.asc`, but the key that makes it is not published on a channel we could confirm, so `build/php/keys/composer.unsigned` records why and the pin's `signature` is `none`. The SHA-256 was cross-checked against the `digest` GitHub records for the release asset when the pin was taken.

To refresh the pin, run `build/php/refresh-pins.sh composer <version>` (it calls `ck-release lock set`), compare the recorded SHA-256 with the asset's digest (`https://api.github.com/repos/composer/composer/releases/tags/<version>` lists `digest` for each asset), compare `LICENSE` with upstream's at the new tag, and update `build/composer/version`. A changed package always gets a new version: write what `ck-release version next composer` prints into `build/composer/version` (for a new upstream, write its number there first).

## Licence

Composer is MIT; the archive carries upstream's `LICENSE` as `licenses/composer/LICENSE`, and the catalog licence is `MIT`. The phar also bundles Composer's own PHP dependencies, which are under their own licences; the archive carries no separate notice for them. **The owner decides before the first `./release.sh composer` whether that is enough, as for Mailpit.**

## Owner release sequence

1. On green `main`, write `catalog/notes/composer-<version>.txt` (rules in `catalog/notes/README.md`). Publish the deb that knows Composer first (0.2.0; `build/deb/README.md`).
2. Run `./release.sh composer`. It checks CI, dispatches `Repack build` with `name=composer`, waits for it and verifies the candidate's release set. It then dispatches `Repack publish` with the same name and waits for it (D27). Last, it prepares the catalog payload with the notes (`--full` measures every release again), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them. `--build-only` stops at the checked candidate.
3. Composer archives attest against `repack-publish.yml`. The runtime name is bound by the build's run title and artifact name, the tag, the descriptor, `SHA256SUMS`, `assets verify` and the owner's signature. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.

**Permanent:** the name `composer` and its signer `repack-publish.yml` cannot change after the first publish.
