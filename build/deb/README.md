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

The package holds exactly `/usr/bin/ck-desktop` (the window, which is also the engine's host and the root helpers), the desktop entry, the icons at 32, 128, 256 and 512, the metainfo, and the notices at `/usr/share/doc/ck-dev/copyright` (every crate of the app, plus Inter and lucide). It ships no CLI: `crates/ck-cli` is a development tool only (D48), and the packages published before it shipped `/usr/bin/ck`, which an upgrade removes. `build/notices/check-deb.sh` checks that contract on every build.

Its `Depends` is pinned in `tauri.conf.json` and asserted by the same script: the app's own libraries, `libnss3-tools`, `libayatana-appindicator3-1` and `libatomic1`, which the Node 26 binary links from the host.

The icon artwork is `apps/desktop/src-tauri/icons/source.svg`. To regenerate the PNGs, run `pnpm -C apps/desktop tauri icon src-tauri/icons/source.svg -o <scratch>` and `... --png 256,512 -o <scratch>`, then copy only `32x32.png`, `128x128.png`, `256x256.png`, `512x512.png`, `icon.icns` and `icon.ico` into `icons/`.

## The CI install test

The "Desktop build" workflow's `install-test` job installs the deb the `deb` job checked (the same hash) in two places:

- **A clean `ubuntu:24.04` container.** apt must resolve `Depends`, the package must hold `/usr/bin/ck-desktop` and no `/usr/bin/ck`, a throwaway certificate is planted under the CA's reserved name, and a test user starts a supervisor with `ck-desktop supervisor run --detached` (found by its program link) while `CK_DEV_HOME` is set, which the packaged program must ignore. After `apt-get remove`: the supervisor has exited, the certificate and its links are gone, the package's files are gone and the user's data folder is kept. After `apt-get purge`: nothing of the package is left outside that home.
- **The runner itself.** A container's `/etc/hosts` is a bind mount, so the hosts part runs here. Foreign lines are written around a marked block; after the removal the block is gone and the foreign lines are byte-identical. A malformed block (BEGIN with no END) is left untouched.

The container part then upgrades the previous published deb (the committed catalog's `app` entry, else the pinned v0.2.0): it installs it, starts the test user's supervisor with that release's `/usr/bin/ck`, and installs the new deb over it with the root helper's copy, `apt-get` flags and environment. The supervisor must still run, `/usr/bin/ck` must be gone, and the removal must still stop that supervisor.

The script finds which place it is in and refuses if that disagrees with the part it was asked for. Never run it on a computer you keep.

## Release notes (v1)

CK Dev for Linux x86_64 (Ubuntu 24.04 and other Debian-based systems).

- **Install:** download the deb and `SHA256SUMS` into one folder (`cd ~/Downloads`, then `curl -fLO` each file from the release), run `sha256sum --check SHA256SUMS` (it prints `<deb>: OK`), then `sudo apt install ./ck-dev_<version>_amd64.deb`. apt may print a notice that the download is performed unsandboxed as root because `_apt` cannot read your home folder; it is harmless. You get the window (CK Dev in the app menu). PHP, Nginx and MySQL are downloaded on demand from the signed catalog; once installed, `php`, `composer`, `mysql` and the other tools work by name in any terminal (Settings → Terminal commands).
- **Upgrade from 0.3.0 on:** **About → Update**. The app downloads the package, asks for your password once, installs it, reopens and restarts the engine; services pause for a few seconds. Without `pkexec` it links to the release page.
- **Upgrade from 0.1.0 or 0.2.0 (once, by hand):** those cannot update themselves. Install the new package over the old one with the commands above (`sudo apt install ./ck-dev_<version>_amd64.deb`). Running services keep running. The window then offers **Restart the engine**, or **Reopen CK Dev** if it was open during the upgrade.
- **Uninstall:** see below. The steps must run in that order.

## Uninstall

1. In the window, open **About → Remove CK Dev from this computer** (0.1.0 and 0.2.0: under Settings). This stops your engine, takes the CA out of your browsers' stores and removes the start-at-login entry and the terminal commands (`php`, `composer`, `mysql` and the others in `~/.local/bin`). It deletes the data folder only if you choose to; that folder holds your databases and installed runtimes. Your site folders are never touched.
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

App releases are tagged `v<version>` (plain semver, Q1). One command releases the app, and your only other step is the Publish click (D41).

1. Write `catalog/notes/ck-dev-<x.y.z>.txt` (rules in `catalog/notes/README.md`), commit it and push it to `main`. It is required, the app shows it before Update, and `release.sh` never adds files itself.
2. From a clean `main` checkout run `./release.sh desktop --release <x.y.z>`. It:
   - checks the version, the notes, that no release or tag `v<x.y.z>` exists, and the `release` environment (`RELEASE_GATE=armed`, the same as the runtime publish jobs);
   - makes one commit, `App version <x.y.z>` (`Cargo.toml`, `Cargo.lock`, `MIN_SEQUENCE`), and pushes it;
   - waits for CI, dispatches Desktop build with `release=true`, and checks the draft it makes;
   - waits for you to publish, checking the draft again while it waits (Ctrl+C pauses; the same command resumes);
   - checks the published release, adds the signed `app` entry to the catalog, signs, uploads, runs Catalog check, and commits and pushes the two catalog files and `RELEASES.md`.

   `./release.sh desktop` alone is the test mode (`release=false`: build and install test only), and `./release.sh status` shows where the job is.

3. The `release` environment has no required reviewer (D27), so the `release` job follows the install test by itself. Read the `install-test` job's result; its upgrade step installs this deb over the previous published one the way the app's root helper does.
4. The command has already checked the draft; check it yourself in GitHub Releases too:
   - It holds exactly `ck-dev_<version>_amd64.deb` and `SHA256SUMS`.
   - `sha256sum --check SHA256SUMS` passes.
   - `gh attestation verify ck-dev_<version>_amd64.deb --repo ckm-php/ckm-dev --signer-workflow ckm-php/ckm-dev/.github/workflows/desktop-build.yml` passes.
5. Only you publish: edit the draft, keep **Set as the latest release** ticked (0.1.0 and 0.2.0 find the update through it), then publish it. Publishing creates the tag.
6. If a run fails after creating the draft, its summary names the draft. Delete that draft by hand, but only while GitHub still labels it Draft, then run the command again with `--retry`. Never delete a published release. A bad release gets a new version.

`./release.sh withdraw app <x.y.z>` signs the next catalog without the app entry. It stops the offer, but it is not a kill switch: see `catalog/README.md`.
