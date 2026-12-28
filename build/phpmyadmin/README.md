# phpMyAdmin runtime build

phpMyAdmin is the web front end to the bundled MySQL. CK Dev serves it on the localhost server (`http://localhost:8900/`, HTTP only) on the newest installed PHP line, logged in as MySQL's passwordless loopback `root` (config auth; `ck_core::config` renders `config.inc.php`). CK Dev repacks the official release; no phpMyAdmin code is changed beyond the list below (D26: Linux only; `build/platforms.sh runtime phpmyadmin`). It goes through the shared repack pair, `Repack build` and `Repack publish` (`.github/workflows/repack-build.yml` and `repack-publish.yml`, input `name=phpmyadmin`).

`build.sh` fetches and verifies the pin, checks that the archive's one top folder is `phpMyAdmin-<version>-all-languages/` and unpacks it with `ck_unpack` (no absolute paths, no `..`, no links out of the tree, no special files), so that folder's contents become the archive root: the runtime folder is Nginx's root. It then requires `index.php`, `libraries/vendor_config.php`, `vendor/autoload.php` and `LICENSE`, and the version in `libraries/classes/Version.php`, and changes the tree:

- `setup/` and `examples/` are removed;
- `libraries/vendor_config.php` is replaced by our tracked copy, [`vendor_config.php`](vendor_config.php): upstream's `RELEASE_5_2_3` file with exactly two changes, `configFile` taken from the `CK_PMA_CONFIG` FastCGI parameter when it is a non-empty string (Nginx passes it only to phpMyAdmin's PHP; it names `<data>/config/phpmyadmin/config.inc.php`) and `versionCheckDefault` false. `build.sh` first checks that the archive's own file still has the SHA-256 our copy was made from, so a new upstream version that changes it stops the build until the copy is redone;
- `licenses/phpmyadmin/` gets upstream's `LICENSE` and our [`CHANGES`](CHANGES), which lists these modifications.

`audit.sh` checks the finished tree statically; nothing is run: only folders and regular files (upstream ships no links), no executable bits, no setuid or setgid bits, no ELF binary, no `setup/` or `examples/`, our `vendor_config.php` in place, both licence files, and between 1,000 and 20,000 files. The tree is packed with `ck-release pack` (licence `GPL-2.0-only`). Files whose names start with a dot (`.rtlcssrc.json`) are kept: the extractor accepts them.

phpMyAdmin is not a service, so the repack build has no contract step for it; the build's static audit is its only check before the release set. No PHP is built on the build machine, and nothing runs phpMyAdmin there.

On Linux the signed catalog supplies `ck install phpmyadmin` (no version: the newest in the catalog); updates go to any newer version, checked by Nginx coming back Running.

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of the one input; `build.sh` checks the size and SHA-256 before it reads the archive, and CI never refreshes the pin.

- **phpMyAdmin 5.2.3:** `https://files.phpmyadmin.net/phpMyAdmin/5.2.3/phpMyAdmin-5.2.3-all-languages.tar.xz`, SHA-256 `57881348297c4412f86c410547cf76b4d8a236574dd2c6b7d6a2beebe7fc44e3`, 7,748,924 bytes. `files.phpmyadmin.net`, phpMyAdmin's own download host, is approved for the pin and the build only (round 31, decision 3b).
- **Checked upstream:** the published `<url>.sha256` gives the same hash, and the detached `<url>.asc` passes `gpgv` against `build/php/keys/phpmyadmin.gpg`, whose allow-list holds only the release manager's key `3D06 A59E CE73 0EB7 1B51 1C17 CE75 2F17 8259 BD92` (from `https://files.phpmyadmin.net/phpmyadmin.keyring`, cross-checked against "Verifying phpMyAdmin releases" in phpMyAdmin's documentation). The pin's `signature` is `gpg`.

To refresh the pin, run `build/php/refresh-pins.sh phpmyadmin <version>` (it checks the `.sha256` and the signature and calls `ck-release lock set`), update `build/phpmyadmin/version`, redo `vendor_config.php` from the new upstream file if `build.sh` says it changed, and update `CHANGES`. A changed package always gets a new version: write what `ck-release version next phpmyadmin` prints into `build/phpmyadmin/version` (for a new upstream, write its number there first).

## Licence

phpMyAdmin is GPL-2.0-only; the archive carries upstream's `LICENSE` at its root and in `licenses/phpmyadmin/`, with `CHANGES` naming every modification and its date, and the catalog licence is `GPL-2.0-only`. The unmodified source is the pinned upstream archive; our modified file is tracked here. phpMyAdmin's bundled `vendor/` libraries keep their own licence files inside the tree.

## Owner release sequence

1. On green `main`, write `catalog/notes/phpmyadmin-<version>.txt` (rules in `catalog/notes/README.md`). Publish the deb that knows phpMyAdmin first (0.2.0; `build/deb/README.md`).
2. Run `./release.sh phpmyadmin`. It checks CI, dispatches `Repack build` with `name=phpmyadmin`, waits for it and verifies the candidate's release set. It then dispatches `Repack publish` with the same name and waits for it (D27). Last, it prepares the catalog payload with the notes (`--full` measures every release again), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them. `--build-only` stops at the checked candidate.
3. phpMyAdmin archives attest against `repack-publish.yml`. The runtime name is bound by the build's run title and artifact name, the tag, the descriptor, `SHA256SUMS`, `assets verify` and the owner's signature. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.

**Permanent:** the name `phpmyadmin` and its signer `repack-publish.yml` cannot change after the first publish.
