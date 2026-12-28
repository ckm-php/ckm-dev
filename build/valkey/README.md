# Valkey runtime build

`Valkey build` (`.github/workflows/valkey-build.yml`) builds Valkey, the BSD-licensed Redis-compatible server, for Linux x86_64 from its pinned source (D26: Linux only; `build/platforms.sh runtime valkey`). The window shows it as "Redis (Valkey)". `build.sh` fetches and verifies the pin, checks the commit the archive was cut from, runs `make BUILD_TLS=no USE_SYSTEMD=no MALLOC=jemalloc` in a cleared environment with the bundled jemalloc and Lua (`EVAL` needs Lua linked into the server), strips `valkey-server` and `valkey-cli`, copies every bundled library's licence into `licenses/`, audits both binaries (`audit.sh`) and packs the tree with `ck-release pack`. The audit is static, with `readelf` only. It requires an x86-64 ELF with the standard loader, no RPATH or RUNPATH, only the base C libraries (`libc`, `libm`, `libpthread`, `librt`, `libdl`), and no build or home path inside. It prints each binary's glibc floor.

The CI contract test (`install::tests::valkey::valkey_candidate_runs_through_the_service_manager`, `#[ignore]`d unless `CK_VALKEY_ARCHIVE` names the candidate) installs the packed archive in an isolated profile through the supervisor's registry and service manager. On a free loopback port it then checks:

- `PING`, `SET` and a Lua `EVAL`;
- the snapshot saved on the SIGTERM stop;
- the key still there after a restart;
- an uninstall that keeps `db/valkey`.

The workflow runs the test by its full path with `--exact` and fails unless exactly one test passed. It publishes nothing.

The app ships no Valkey binary. On Linux the signed catalog supplies `ck install valkey` (no version: the newest in the catalog), and updates stay within the installed minor line (9.2.x), as MySQL stays within 8.4.x: a newer server can write a `dump.rdb` an older one cannot read, which would break a rollback. The data lives in `<data>/db/valkey/`, outside `runtimes/`, so updates and uninstalls never touch it.

## Pin provenance

`catalog/sources.lock.json` records the URL, SHA-256, size and licence of the one input; `build.sh` checks the size and SHA-256 before it unpacks anything, and CI never refreshes the pin.

- **Valkey 9.2.2:** GitHub's tag archive, `https://github.com/valkey-io/valkey/archive/refs/tags/9.2.2.tar.gz` (it redirects to `codeload.github.com`, one of GitHub's asset hosts), SHA-256 `3f9c5968701a17f16497f77396e2d1ea658c65533a455a0584d7d93fb6c072c8`, 5,261,172 bytes.
- **No upstream signature:** Valkey publishes no signature or checksum for the tag archive, so the pin's `signature` is `none`. Instead, `build.sh` reads the commit id that `git archive` embeds in the tarball (`git get-tar-commit-id`) and refuses anything but `c949477343c6fcdd984530d905f8b73f35951da8`, the commit of tag `9.2.2`. A swapped archive would need both a SHA-256 collision and that commit.
- We do not use the official `download.valkey.io` binary. That host is not an approved build host, it publishes only a checksum from the same host, and its binary links the host's libsystemd and OpenSSL 3.

To refresh the pin, run `build/php/refresh-pins.sh valkey <version>` (it calls `ck-release lock set`). Then update `VALKEY_COMMIT` in `build.sh` to the new tag's commit, checked on GitHub, and `build/valkey/version`. A changed package always gets a new version: write what `ck-release version next valkey` prints into `build/valkey/version` (for a new upstream, write its number there first).

## Licence

The archive's catalog licence is the SPDX expression `build.sh` passes to `ck-release pack`:

`BSD-3-Clause AND BSD-2-Clause AND MIT AND BSL-1.0 AND (CC0-1.0 OR BSD-2-Clause) AND (Apache-2.0 OR MIT OR BSL-1.0)`

That is Valkey itself and libvalkey (BSD-3-Clause) and what else is linked into the two binaries, as each file in `licenses/` states it: jemalloc, linenoise and lz4 (BSD-2-Clause), Lua (MIT), fpconv (BSL-1.0), hdr_histogram (CC0-1.0 or BSD-2-Clause) and fast_float (Apache-2.0, MIT or BSL-1.0). Each text is in the archive's `licenses/`, and the SPDX texts Valkey's sources refer to are in `licenses/spdx/`. **The owner confirms this expression against the built tree before the first `./release.sh valkey`:** the catalog licence is signed, and a release cannot be changed afterwards.

## glibc floor

The audit prints the newest glibc symbol version each binary needs. A local build on a newer toolchain measured 2.38 for both binaries. CI's `ubuntu-24.04` build is authoritative: read the `audit:` lines in the "Build and audit Valkey" step, and note the floor in the release notes if it is above what the app's deb supports.

## Owner release sequence

1. On green `main`, write `catalog/notes/valkey-<version>.txt` (rules in `catalog/notes/README.md`). Publish the deb that knows Valkey first (0.2.0; `build/deb/README.md`): an older app would show the row but could not run it.
2. Run `./release.sh valkey`. It checks CI, dispatches the clean `Valkey build` (Linux x86_64, with the contract test), waits for it and verifies the candidate's release set. It then dispatches `Valkey publish` and waits for that too (D27: no UI approval; review the printed hashes while it runs). Last, it prepares the catalog payload with the notes (`--full` measures every release again), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them. `--build-only` stops at the checked candidate. Without a passphrase-free default key, it stops at the printed sign block and waits for the sign.
3. The command downloads and attests only the new Valkey release and carries the rest from the served catalog (`--full` measures everything again). Each archive is attested against its own publish workflow: Valkey archives against `valkey-publish.yml`. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.

**The name is permanent:** the first published `valkey-*` release fixes the catalog name, tag prefix and data folder. Confirm the name before the first `./release.sh valkey`.
