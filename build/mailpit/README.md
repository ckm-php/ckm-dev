# Mailpit runtime build

Mailpit catches the mail local sites send: an SMTP server on `127.0.0.1:11025` and an inbox on `http://127.0.0.1:18025/`. CK Dev repacks the official Linux x86_64 release; no Mailpit bytes are rebuilt (D26: Linux only; `build/platforms.sh runtime mailpit`). It goes through the shared repack pair, `Repack build` and `Repack publish` (`.github/workflows/repack-build.yml` and `repack-publish.yml`, input `name=mailpit`), which also carries the other repacked runtimes.

`build.sh` fetches and verifies the pin. It refuses an archive that does not hold exactly `LICENSE`, `README.md` and `mailpit` as regular files, checking the listing before anything is unpacked. `audit.sh` checks with `readelf` only that `mailpit` is an x86-64 ELF64 executable with no program interpreter and no dynamic section, so it needs nothing from the host. The tree is `bin/mailpit` and `licenses/mailpit.txt`, packed with `ck-release pack`.

The CI contract test (`install::tests::mailpit::mailpit_candidate_runs_through_the_service_manager`, `#[ignore]`d unless `CK_MAILPIT_ARCHIVE` names the candidate) installs the packed archive in an isolated profile through the supervisor's registry and service manager. On two free loopback ports it then checks:

- both ports come up;
- the inbox answers 403 to a foreign Host and 200 to `localhost` (`--allowed-hosts`; a later pin must keep the flag);
- the exact command PHP's `sendmail_path` runs (`mailpit sendmail -S`) delivers a message that the HTTP API lists;
- the SIGTERM stop ends the server;
- the message is still there after a restart.

The workflow runs the test by its full path with `--exact`, fails unless exactly one test passed, and hands on the candidate only after that step ran. It publishes nothing.

The app ships no Mailpit binary. On Linux the signed catalog supplies `ck install mailpit` (no version: the newest in the catalog); updates go to any newer version. Its database lives in `<data>/db/mailpit/`, outside `runtimes/`.

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of the one input; `build.sh` checks the size and SHA-256 before it reads the archive, and CI never refreshes the pin.

- **Mailpit 1.35.1:** the GitHub release asset `https://github.com/axllent/mailpit/releases/download/v1.35.1/mailpit-linux-amd64.tar.gz`, SHA-256 `f4c0d62fcb32faa9747037990dc7667a255224055c9ed482511448fd85e94e20`, 11,293,929 bytes.
- **No upstream signature:** Mailpit publishes no signature or checksum file, so the pin's `signature` is `none`. The SHA-256 was cross-checked against the digest GitHub records for the release asset when the pin was taken.

To refresh the pin, run `build/php/refresh-pins.sh mailpit <version>` (it calls `ck-release lock set`), compare the recorded SHA-256 with the asset's digest on GitHub (`gh api repos/axllent/mailpit/releases/tags/v<version>` lists `digest` for each asset), and update `build/mailpit/version`. A changed package always gets a new version: write what `ck-release version next mailpit` prints into `build/mailpit/version` (for a new upstream, write its number there first).

## Licence

Upstream ships one licence, MIT, as `LICENSE`; the archive carries it as `licenses/mailpit.txt`, and the catalog licence is `MIT`. Mailpit is a statically linked Go program, so the binary also embeds the Go standard library and Mailpit's Go module dependencies, which are under their own licences (mostly BSD-3-Clause, MIT and Apache-2.0). Upstream's release ships no notice for them. **The owner decides before the first `./release.sh mailpit` whether that is enough or the archive should carry those notices too.**

## Owner release sequence

1. On green `main`, write `catalog/notes/mailpit-<version>.txt` (rules in `catalog/notes/README.md`). Publish the deb that knows Mailpit first (0.2.0; `build/deb/README.md`): an older app would show the row but could not run it.
2. Run `./release.sh mailpit`. It checks CI and dispatches `Repack build` with `name=mailpit` (the contract test included). It waits for the build and verifies the candidate's release set (`build/repack/check-release.sh mailpit`). It then dispatches `Repack publish` with the same name and waits for it (D27: no UI approval; review the printed hashes while it runs). Last, it prepares the catalog payload with the notes (`--full` measures every release again), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them. `--build-only` stops at the checked candidate.
3. Mailpit archives attest against `repack-publish.yml`, the workflow that published them. The attestation proves which workflow built the bytes. The runtime name is bound by the build's run title and artifact name, the tag, the descriptor, `SHA256SUMS`, `assets verify` and the owner's signature. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.

**Permanent:** the name `mailpit` and its signer `repack-publish.yml` cannot change after the first publish: every later catalog verifies the release against that workflow.
