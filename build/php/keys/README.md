# Upstream signing keys

`refresh-pins.sh` checks upstream signatures against the files in this folder. The build itself never reads them: it trusts only the SHA256 pins in `catalog/sources.lock.json`.

## Files

| File                       | Holds                                                                                         |
| -------------------------- | --------------------------------------------------------------------------------------------- |
| `<component>.gpg`          | The pinned OpenPGP keyring: the upstream public keys (for `phpmyadmin`, only its release key) |
| `<component>.fingerprints` | The allow-list: which keys in that keyring may sign the component                             |
| `libsodium.minisign.pub`   | libsodium's minisign public key, in minisign's own two-line format                            |
| `<component>.unsigned`     | Instead of the two above: why no keyring is pinned for a component                            |

GPG components: `php`, `openssl`, `curl`, `icu`, `zlib`, `phpmyadmin`, `composer` and `adminer`. Each needs both its `.gpg` and its `.fingerprints` file, or else a `.unsigned` note. A component with none of these, or with no listed fingerprint, cannot be pinned: `refresh-pins.sh` stops rather than record a weaker check.

`node` is checked through its signed checksum list instead: `SHASUMS256.txt.sig`, the detached signature on `SHASUMS256.txt` in the release's folder on `nodejs.org`, must verify against `node.gpg` and `node.fingerprints`, and the tarball's SHA256 must be the one that list gives. It takes no `.unsigned` note. (The `.asc` beside it is clearsigned, which the check refuses, so it is not used.)

A `.unsigned` note is for a component whose signing key is not published on an approved host. Its lines, without `#` comments, give the reason, which must not be empty. `refresh-pins.sh` then skips the signature with a warning and records only what it did check (`sha256-file` or `none`). A note next to a keyring stops the script. The owner reviews each note in the diff.

## Keyring

- A `.gpg` file may be binary or ASCII-armoured. `gpgv` reads only binary keyrings, so `refresh-pins.sh` de-armours an armoured one into its temporary folder first (with `gpg --dearmor`, which needs no agent and no keyring).
- `gpgv` runs with `--homedir` set to a new, empty temporary folder and `--keyring` set to this file, so the user's own keyring is never read or changed.
- `gpgv` treats every key in the keyring as trusted and does not check expiry or revocation (`man gpgv`). That is why the allow-list exists.

## Allow-list format

```text
# Comments start with '#'. Blank lines are ignored.
0123456789ABCDEF0123456789ABCDEF01234567  # Name of the key's owner
```

- One fingerprint per line: exactly 40 hex digits. Spaces inside it are allowed, so a fingerprint can be copied as upstream prints it. Case does not matter.
- Any other line stops the script.
- List the **primary key** fingerprint. `refresh-pins.sh` reads gpgv's `--status-fd` output. GnuPG's `DETAILS` file defines `VALIDSIG`: its first argument is the fingerprint of the key that made the signature (a subkey, when a subkey signed), and its tenth, when present, is the primary key's. A signature passes when either one is on the list.
- At least one valid signature from a listed key is required. A `BADSIG`, `ERRSIG` or `REVKEYSIG` line, or a non-zero exit from `gpgv`, fails the check.

The fingerprint above is a dummy that only shows the format.

## Filling and changing the keys

The keys are pinned by a person, never by a script or CI:

1. Download the upstream key file from the component's own key page.
2. Compare each key's fingerprint with a second source, such as the release announcement or the project's site.
3. Save the keyring as `<component>.gpg`, and list the fingerprints, with each owner's name, in `<component>.fingerprints`.
4. Record below where each one came from.

The owner reviews these files in the diff, like the lock.

Pinned on 2026-11-19. PHP's allow-list was extended on 2026-11-28 with the 8.2, 8.3 and 8.4 signers and re-cross-checked against the existing 8.5 signer. phpMyAdmin's key and Composer's note were added on 2026-12-25, Node's keys on 2026-12-30, Adminer's note on 2026-12-31. Each `.fingerprints` file repeats its sources.

| Component    | Key source (file as downloaded)                                                                                                                                                                                                             | Second source for the fingerprints                                                                                                                                                  |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `php`        | `https://www.php.net/distributions/php-keyring.gpg`                                                                                                                                                                                         | `https://www.php.net/gpg-keys.php`                                                                                                                                                  |
| `openssl`    | `packaging/common/openssl-release-keys.asc` in `https://github.com/openssl/packages`, commit `4de93290fbaaf299701a6511dab30e7bc6b3baae`                                                                                                     | `https://openssl-library.org/source/` and `doc/fingerprints.txt` in `https://github.com/openssl/openssl`                                                                            |
| `curl`       | `mykey.asc` in `https://github.com/bagder/daniel.haxx.se`, commit `fc396d15ec73e9f7b75f62c60349d36e8f3ca8f3`                                                                                                                                | `docs/VERIFY.md` in `https://github.com/curl/curl`                                                                                                                                  |
| `icu`        | `KEYS` in `https://github.com/unicode-org/icu`, commit `9e68dceba9994dfc5b11d8e9c4987b0d323f6d46`                                                                                                                                           | None: ICU publishes no fingerprint outside `KEYS`                                                                                                                                   |
| `zlib`       | None on an approved host: `zlib.unsigned`                                                                                                                                                                                                   | —                                                                                                                                                                                   |
| `phpmyadmin` | `https://files.phpmyadmin.net/phpmyadmin.keyring`; only the release manager's key (Isaac Bennetch, `3D06A59E…8259BD92`) is exported into `phpmyadmin.gpg`                                                                                   | "Verifying phpMyAdmin releases" in `https://docs.phpmyadmin.net/en/latest/setup.html`                                                                                               |
| `composer`   | None on a channel we could confirm: `composer.unsigned`                                                                                                                                                                                     | —                                                                                                                                                                                   |
| `adminer`    | None: upstream signs nothing; `adminer.unsigned`                                                                                                                                                                                            | —                                                                                                                                                                                   |
| `node`       | `keys/<fingerprint>.asc` in `https://github.com/nodejs/release-keys`, commit `aa9c60e03ede6da1e133786ee621a6083b3a5e71`: the eight active releasers and the retired key that signed 20.20.2 (`CC68F5A3…5B0A215F`), exported into `node.gpg` | The "Release keys" section of `README.md` in `https://github.com/nodejs/node`, commit `403d5e95e69d66ced130459362f663c0a74cc4e2`                                                    |
| `libsodium`  | `installation/README.md` in `https://github.com/jedisct1/libsodium-doc`, commit `38a790805a1848fd7badb02c109e146cac6755ac` (minisign key)                                                                                                   | `README.md` in `https://github.com/jedisct1/minisign` and `https://doc.libsodium.org/installation`. `minisign` was not installed for the 1.0.22 refresh, so that pin records `none` |

PHP's release managers change per line. The `php` list must hold the managers of every line in `catalog/php-lines.json`.

## Without a signature

- **libsodium:** signed with minisign. When `minisign` is not installed, `refresh-pins.sh` prints a warning and records the pin with signature `none`, because the lock records only what was really checked. Install `minisign` and run the refresh again to record `minisig`.
- **zlib:** see `zlib.unsigned`. The pin records `none`.
- **Composer:** see `composer.unsigned`. The pin records `none`; whoever refreshes it compares the SHA-256 with the `digest` GitHub's API gives for the release asset (`https://api.github.com/repos/composer/composer/releases/tags/<version>`).
- **Adminer:** see `adminer.unsigned`. Upstream publishes no signature, checksum file or key; the pin records `none`, and whoever refreshes it compares the SHA-256 with the `digest` GitHub's API gives for the release asset (`https://api.github.com/repos/vrana/adminer/releases/tags/v<version>`).
- **phpredis:** like Valkey and Mailpit, a GitHub archive with no upstream signature or checksum file. The pin records `none`, and the owner reviews the hash.
- **sqlite, pkgconf, patchelf, valkey and mailpit:** nothing upstream is checked besides the download. The pin records `none`, and the owner reviews the hash.
- **PostgreSQL:** postgresql.org signs no release; it publishes a `.sha256` beside each tarball on the same host, and the pin records `sha256-file`. As a second channel, `refresh-pins.sh` requires the tarball to be the `git archive` of the commit that the mirror's tag `REL_<X>_<Y>` names in `https://github.com/postgres/postgres`, and to hold exactly the tree of GitHub's archive of that tag.
- **libedit2, libedit-dev, libbsd0 and libmd0:** Ubuntu 24.04 packages, pinned like libaio: the pin records `none`. Whoever refreshes them checks each `.deb` by hand against the `Packages` index of `noble`, `noble-updates` or `noble-security` on `archive.ubuntu.com` (or `security.ubuntu.com`), whose `InRelease` is signed by the Ubuntu archive key `F6EC B376 2474 EDA9 D21B 7022 8719 20D1 991B C93C`.
