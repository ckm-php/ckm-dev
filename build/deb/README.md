# The Linux deb (D29, D33)

`pnpm tauri build --bundles deb` builds `ck-dev_<version>_amd64.deb`. The files here shape it:

| File                          | What it is                                                                                                                                                                                                 |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ck-dev.desktop.hbs`          | The desktop entry template (`desktopTemplate`): `Categories=Development;`, `Keywords`, `StartupWMClass`.                                                                                                   |
| `dev.ck.desktop.metainfo.xml` | AppStream metadata, installed at `/usr/share/metainfo/`. Check it with `appstreamcli validate --no-net`.                                                                                                   |
| `prerm.sh`                    | On `remove` only: `/usr/bin/ck-desktop pkg-prerm` stops every user's engine (SIGTERM, one bounded wait), takes the marked block out of `/etc/hosts` and removes the system CA. It never fails the removal. |
| `postrm.sh`                   | On `remove` and `purge`: a fallback for the system CA only (the reserved file and its links). It never edits `/etc/hosts`.                                                                                 |
| `install-test.sh`             | The CI install test (GitHub Actions only; it refuses elsewhere).                                                                                                                                           |
| `release-draft.sh`            | The release job's draft steps.                                                                                                                                                                             |

The package holds exactly `/usr/bin/ck-desktop` (the window) and `/usr/bin/ck` (the CLI), the desktop entry, the icons at 32, 128, 256 and 512, the metainfo, and the notices at `/usr/share/doc/ck-dev/copyright` (every crate of both programs, plus Inter and lucide). `build/notices/check-deb.sh` checks that contract on every build.

The icon artwork is `apps/desktop/src-tauri/icons/source.svg`. To regenerate the PNGs, run `pnpm -C apps/desktop tauri icon src-tauri/icons/source.svg -o <scratch>` and `... --png 256,512 -o <scratch>`, then copy only `32x32.png`, `128x128.png`, `256x256.png`, `512x512.png`, `icon.icns` and `icon.ico` into `icons/`.

## The CI install test

The "Desktop build" workflow's `install-test` job installs the deb the `deb` job checked (the same hash) in two places:

- **A clean `ubuntu:24.04` container.** apt must resolve `Depends`, then `ck --version` and `ck paths` run, a throwaway certificate is planted under the CA's reserved name, and a test user starts a supervisor. After `apt-get remove`: the supervisor has exited, the certificate and its links are gone, the package's files are gone and the user's data folder is kept. After `apt-get purge`: nothing of the package is left outside that home.
- **The runner itself.** A container's `/etc/hosts` is a bind mount, so the hosts part runs here. Foreign lines are written around a marked block; after the removal the block is gone and the foreign lines are byte-identical. A malformed block (BEGIN with no END) is left untouched.

The script finds which place it is in and refuses if that disagrees with the part it was asked for. Never run it on a computer you keep.

## Release notes (v1)

CK Dev for Linux x86_64 (Ubuntu 24.04 and other Debian-based systems).

- **Install:** download the deb and `SHA256SUMS` into one folder (`cd ~/Downloads`, then `curl -fLO` each file from the release), run `sha256sum --check SHA256SUMS` (it prints `<deb>: OK`), then `sudo apt install ./ck-dev_<version>_amd64.deb`. apt may print a notice that the download is performed unsandboxed as root because `_apt` cannot read your home folder; it is harmless. You get the window (CK Dev in the app menu) and the `ck` command. PHP, Nginx and MySQL are downloaded on demand from the signed catalog.
- **Upgrade:** install the new package over the old one. Running services keep running. The window then offers **Restart the engine**, or **Reopen CK Dev** if it was open during the upgrade.
- **Update notice:** at each start the app checks this repository's latest release once and shows a notice when a newer `v<version>` exists. It downloads nothing.
- **Uninstall:** see below. The steps must run in that order.

## Uninstall

1. In the window, open **Settings → Remove CK Dev from this computer** (or run `ck uninstall --all` in a terminal; add `--purge-data` to delete the data folder as well). This stops your engine, takes the CA out of your browsers' stores and removes the start-at-login entry. It deletes the data folder only if you choose to; that folder holds your databases and installed runtimes. Your site folders are never touched.
2. Run `sudo apt remove ck-dev`. This stops every user's engine, removes the CA from the system store, and removes the `.test` block from `/etc/hosts`.
3. Optionally, run `sudo apt purge ck-dev`.

### If something was left behind

- **The hosts block.** This happens if the removal could not run the app's helper (for example, the package files were already damaged). The lines are harmless `127.0.0.1 <site>.test` entries. To remove them, run `sudoedit /etc/hosts` and delete every line from `# ck-dev sites BEGIN` to `# ck-dev sites END`, including both markers. Leave every other line as it is.
- **The system CA.** Check whether `/usr/local/share/ca-certificates/ck-dev-ca.crt` still exists. If it does, run `sudo rm /usr/local/share/ca-certificates/ck-dev-ca.crt`, then `sudo update-ca-certificates --fresh`.
- **Step 1 was skipped.** The easiest fix is to install the package again, run step 1, then remove the package. To clean up by hand instead:
  - In each browser's certificate settings, delete "CK Dev Local CA".
  - Delete `~/.config/autostart/dev.ck.desktop.desktop`.
  - If you want your data gone too, delete `~/.local/share/ck-dev`.

## Releasing (the owner)

App releases are tagged `v<version>` (plain semver, Q1). The workflow builds, checks, install-tests, attests and creates a **draft**. It never publishes. Publishing is your click.

1. In the release commit, bump the workspace version in `Cargo.toml` (for example to `1.0.0`). Then run `cargo update --workspace` so `Cargo.lock` carries the new version, because every build step runs with `--locked`. Commit both files and push to `main`.
2. Run `./release.sh desktop --release` from a clean `main` checkout (D34). It dispatches Desktop build with `release=true`, waits, and checks the draft `v<version>`. `./release.sh desktop` alone is the test mode (`release=false`: build and install test only), and `./release.sh status` shows where the job is. Run `./release.sh desktop --release` once more right before you publish: it checks the draft again, so a changed asset is caught (only while `main` is still at the build commit).
   - The `release` job runs only on `main`. It refuses when a release, draft or tag `v<version>` already exists. It needs the `release` environment to hold `RELEASE_GATE=armed`, the same as the runtime publish jobs.
3. The `release` environment has no required reviewer (D27), so the `release` job follows the install test by itself. Read the `install-test` job's result.
4. The command has already checked the draft; check it yourself in GitHub Releases too:
   - It holds exactly `ck-dev_<version>_amd64.deb` and `SHA256SUMS`.
   - `sha256sum --check SHA256SUMS` passes.
   - `gh attestation verify ck-dev_<version>_amd64.deb --repo ckm-php/ckm-dev --signer-workflow ckm-php/ckm-dev/.github/workflows/desktop-build.yml` passes.
5. Only you publish: edit the draft, tick **Set as the latest release**, then publish it. Publishing creates the tag. The app's update notice reads the latest-release address, so a release that is not marked latest is never announced.
6. If a run fails after creating the draft, its summary names the draft. Delete that draft by hand, but only while GitHub still labels it Draft, then run the command again with `--retry`. Never delete a published release. A bad release gets a new version.
