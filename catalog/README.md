# Catalog

The runtime catalog lists every file ckm-dev downloads: the exact URL, SHA256, size, version, OS and CPU of each (D3). The owner signs it offline, and it is published on GitHub Releases (D6, D25). The app checks it with `ck_core::catalog`.

Where everything lives:

- **Runtime releases.** Each runtime version is one release, tagged `<name>-<version>`, for example `php-8.5.12-ck1`. It holds one archive per OS, each archive's descriptor (`.json`) and `SHA256SUMS`. The component's publish workflow attests the archives from a clean CI candidate and publishes the immutable release. See the PHP runbook below or the release sequence of [Nginx](../build/nginx/README.md), [MySQL](../build/mysql/README.md), [Valkey](../build/valkey/README.md), [Mailpit](../build/mailpit/README.md), [Composer](../build/composer/README.md), [phpMyAdmin](../build/phpmyadmin/README.md), [Adminer](../build/adminer/README.md), [Node](../build/node/README.md) or [PostgreSQL](../build/postgresql/README.md). Runtimes we build (PostgreSQL among them) have their own build and publish pair; runtimes we repack from a pinned upstream release (Mailpit, Composer, phpMyAdmin, Adminer and Node) share one pair, `repack-build.yml` and `repack-publish.yml`, chosen by its `name` input (and, for Node, its `line` input: the major). Each Node major is its own release, `node-<version>`, and its own job, `node-<major>`.
- **The catalog.** `catalog-v1.json` lives on the fixed release `catalog-v1` and is replaced in place at each re-signing. Its URL is compiled into the app (`CATALOG_URL` in `crates/ck-core/src/catalog/trust.rs`): `https://github.com/ckm-php/ckm-dev/releases/download/catalog-v1/catalog-v1.json`.
- **The keys.** Two Ed25519 release keys (A, the primary, and B, the backup) have their public halves compiled into the app. Their private halves stay with the owner, always encrypted.

Catalog sequence 1 is published. The owner's two public keys are compiled into `RELEASE_KEYS` (key A signs; key B is the offline backup), so a release build accepts only a catalog signed by one of them. Sequence 1 lists PHP 8.5.13 only: the existing immutable PHP 8.5.12 and 7.4.33 releases are not approved for installation from the catalog. Do not change or delete those releases.

## Tracked files

| File                | What it holds                                                                                                                                                                                                                                                                                                       | Who writes it                                                                                                                                                                     |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sources.lock.json` | One pin for each source file the PHP build downloads: name, version, URL, SHA256, size, licence, and what the pin refresh checked upstream besides the hash (`gpg`, `minisig`, `sha256-file` or `none`). A `php-patches` pin also records `patch_sha256`; a `php-backport` pin records its patch file's own SHA256. | Only `ck-release lock set` and `lock remove`, which `build/php/refresh-pins.sh` calls when a person refreshes a pin. The owner reviews the diff. The build and CI never write it. |
| `php-lines.json`    | The PHP lines we build. Each line has its library stack, `build`, catalog licence, `security_until`, `patches` on an end-of-life line, and extension classes (built in, default, optional). Each stack names the version series of the libraries that differ between stacks.                                        | By hand, through a plan. It holds no pins.                                                                                                                                        |
| `payload-v1.json`   | The unsigned payload of the published catalog: the exact bytes that were signed. It arrives with the first data-only commit (runbook step 9).                                                                                                                                                                       | Only `ck-release payload build`, run by the owner. Prettier ignores it.                                                                                                           |
| `catalog-v1.json`   | The signed envelope that is uploaded to the `catalog-v1` release. The next signing reads it as `--previous`. It arrives with the first data-only commit.                                                                                                                                                            | Only `ck-release sign`, run by the owner. Prettier ignores it.                                                                                                                    |

- The rules for the first two files are in `build/php/README.md` ("Frozen interfaces"). `ck-release` refuses a lock that is not in its canonical form, an unknown field, a URL outside `APPROVED_HOSTS` in `crates/ck-release/src/lock.rs`, and duplicates.
- Check both: `cargo run -p ck-release -- lock check`. A line past its `security_until` without `patches` is a warning there, not a failure; it is refused only at release time (`version next php`, `version check php`, and `lock check --release <line>...`, which `php-publish.yml`'s `prepare` job runs).
- A PHP patch refresh replaces the previous source pin for the same minor line.
- An end-of-life line (8.0, 8.1, 8.2; D49) also has a `php-patches` pin and `build/php/patches/<line>/0000-security.patch`, both written by `build/php/refresh-pins.sh php-patches` (see `build/php/patches/README.md`). 8.2 has no patch until Remi Collet has a branch for it. A CVE fix that no upstream branch carries is a `php-backport` pin and `build/php/patches/<line>/0001-<id>.patch`, on any line, both written by `build/php/refresh-pins.sh php-backport`.
- Before a new PHP job dispatches anything, `./release.sh php <line>` compares an end-of-life line's backports pin with Remi's branch as it is now (`build/php/refresh-pins.sh php-patches-head <line>`, read-only; it prints the branch head, or an empty line). It refuses when the head has moved, the branch is gone, or a line without a pin has a branch. The owner can override with `./release.sh php <line> --allow-stale-backports "<reason>"` (php jobs only, one job at a time); the problem and the reason are kept in the job's state.
- A PHP release goes in this order: refresh the line's `php` pin; refresh its security patch if it is end-of-life; review the lock diff and the patch; commit and push; then the dated release below.
- The build hosts are for the build and the pin refresh only. The app's downloader still allows only `github.com` and GitHub's asset hosts.
- A commit that changes `payload-v1.json` or `catalog-v1.json` does not rebuild PHP: full PHP builds are manual dispatches, and CI only lints the build scripts.

## Format

The format and the app's checks below were built in M1b (round 7) and confirmed by the owner on 2026-11-19.

There is one published file per schema, `catalog-v1.json`. It is a single JSON envelope, with no detached signature file:

```json
{
  "format": 1,
  "key_id": "<16 lower-case hex>",
  "payload": "<standard base64, with padding>",
  "signature": "<standard base64 of 64 bytes>"
}
```

- **`signature`:** Ed25519 over the bytes `ck-dev catalog v1\n` followed by the decoded payload bytes.
- **`key_id`:** the first 8 bytes of the SHA-256 of the 32-byte public key, in hex.
- **Limits:** the file is at most 1 MiB. Unknown fields are refused at every level.

The decoded payload (schema 1):

```json
{
  "schema": 1,
  "sequence": 1,
  "expires": 1802822400,
  "runtimes": [
    {
      "name": "php",
      "version": "8.5.12-ck1",
      "license": "PHP-3.01",
      "artifacts": [
        {
          "os": "linux",
          "arch": "x86_64",
          "url": "https://github.com/ckm-php/ckm-dev/releases/download/php-8.5.12-ck1/php-8.5.12-ck1-linux-x86_64.tar.gz",
          "sha256": "<64 lower-case hex>",
          "size": 31457280,
          "format": "tar.gz"
        }
      ]
    }
  ]
}
```

After an app release the payload also ends with the app's own entry (D40). It is left out entirely before then, so such a payload keeps the same bytes, and apps 0.1.0 and 0.2.0 ignore it:

```json
"app": {
  "version": "0.3.0",
  "notes": "Updates from inside the app.",
  "artifacts": [
    {
      "os": "linux",
      "arch": "x86_64",
      "url": "https://github.com/ckm-php/ckm-dev/releases/download/v0.3.0/ck-dev_0.3.0_amd64.deb",
      "sha256": "<64 lower-case hex>",
      "size": 11450168,
      "kind": "deb"
    }
  ]
}
```

- **`app`:** `version` is exactly `X.Y.Z`; `notes` are required and follow the rules in `catalog/notes/README.md`; each artifact's size is 1 byte to 256 MiB; no two artifacts share an OS and CPU.

- **`sequence`:** must be higher in every catalog published after this one. An app refuses a lower sequence, and refuses the same sequence with different contents.
- **`expires`:** Unix seconds. Nothing is accepted or installed at or after it; versions already installed keep working. A catalog lives 90 days and is re-signed at least every 60. `sign` accepts an expiry 7 to 100 days ahead.
- **`name`:** `[a-z0-9][a-z0-9-]{0,31}`, and not a Windows device name.
- **`version`:** `[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}`, with no `..`, no trailing dot, and no Windows device name as its stem. Two versions that differ only in case are duplicates.
- **`os`:** `linux`, `macos` or `windows`.
- **`arch`:** `x86_64` or `aarch64`.
- **`format`:** `tar.gz` or `zip`.
- **`size`:** the exact size, from 1 byte to 2 GiB.
- **`url`:** starts at `https://github.com/`. GitHub's redirects to `release-assets.githubusercontent.com` or `objects.githubusercontent.com` are followed, at most 5. `payload build` writes each runtime URL as `https://github.com/ckm-php/ckm-dev/releases/download/<name>-<version>/<file>` and the app's as `…/releases/download/v<X.Y.Z>/ck-dev_<X.Y.Z>_amd64.deb`, and `sign` refuses any other.
- **Archives:** unpacked as they are into `runtimes/<name>/<version>/`, with no strip-components. They hold only files, folders and relative symlinks that stay inside the archive. Windows archives hold no links at all.

## Release command (short path)

From a clean checkout of `main`, a release is one command (D34):

```bash
./release.sh php 8.5             # one PHP line
./release.sh php 8.1 --allow-stale-backports "<reason>"   # owner override, see "Tracked files"
./release.sh nginx               # the version in build/nginx/version
./release.sh mysql               # the version in build/mysql/version (Linux only, D26)
./release.sh valkey              # the version in build/valkey/version (Linux only)
./release.sh mailpit             # the version in build/mailpit/version, through the repack pair (Linux only)
./release.sh composer            # the version in build/composer/version, through the repack pair (Linux only)
./release.sh phpmyadmin          # the version in build/phpmyadmin/version, through the repack pair (Linux only)
./release.sh adminer             # the version in build/adminer/version, through the repack pair (Linux only; app 1.0.4 first)
./release.sh node 22             # one Node major: the version in build/node/lines/22, through the repack pair (Linux only)
./release.sh postgresql          # the version in build/postgresql/version (Linux only)
./release.sh re-sign             # the 60-day expiry refresh, no new runtime
./release.sh withdraw <name> <version> [--last]   # next sequence without that version
./release.sh restore <name> <version>             # next sequence with it back
./release.sh desktop             # build and install test only
./release.sh desktop --release <x.y.z>            # the app release: see build/deb/README.md
./release.sh withdraw app <x.y.z>                 # the catalog without the app entry
./release.sh valkey mailpit composer phpmyadmin   # several runtimes in one command
./release.sh node 16 node 18 node 20 node 22 node 24 node 26 postgresql   # every Node major and PostgreSQL
./release.sh php 8.5 --full      # measure every release again, not only the new one
./release.sh status              # every job's phase and next action; read-only
```

### A dated release, step by step

New builds take a dated version (D43), such as `8.5.13-20261228-01` (UTC date, then a number).

1. Print the next version:

   ```bash
   cargo run -p ck-release --locked -- version next php 8.5   # or: version next nginx, version next node 22, version next postgresql
   ```

2. Write it down:
   - **PHP:** only the date part goes into the line's `build` in `catalog/php-lines.json`, such as `"20261228-01"`.
   - **Node:** each major has its own file, `build/node/lines/<major>`, with the whole version; `version next node <major>` reads it. A new upstream patch of a major is pinned first (`build/node/README.md`).
   - **Every other runtime:** the whole version goes into `build/<name>/version`. For a new upstream version, write the new upstream number there first, then run `version next`.
3. Write `catalog/notes/<name>-<version>.txt` (the whole version).
4. Commit, push, and run `./release.sh php 8.5` (or `./release.sh nginx`).

**Preview.** Before it dispatches anything, the command checks that the version is newer than the catalog's and, for a dated build, that the catalog offers app 1.0.0 or newer. It checks again before it takes the catalog. So the first dated runtime is refused until the app release is done (`./release.sh desktop --release <x.y.z>`, 1.0.0 or newer). `ck-release sign` is the authority.

### Incremental or `--full`

By default a job downloads and attests only its own release (the app release: its deb; `withdraw`: nothing). Every other entry is carried from the served catalog exactly as signed, notes included. `withdraw` and `restore` work the same way.

Add `--full` to measure everything again:

- when the served catalog has expired (the command refuses it and names the command);
- after anything that may have changed a published release, or to publish a fixed note of an old version (`re-sign` does both too).

`--full` goes with a runtime job, `desktop --release`, `withdraw` or `restore`. `re-sign` is always full. It is refused with a test-mode `desktop`, in a several-job command, and once the catalog is prepared. The job remembers it when it resumes.

**CI is skipped on catalog commits.** A push that changes only the two catalog files and `RELEASES.md` runs no CI. The command takes the run of the nearest commit below that changed something else.

**A new runtime needs an app that knows it.** Publish the app release that adds a runtime before that runtime's first release enters the catalog: an older app lists it as a row that installs but never runs. For Valkey, Mailpit, Composer and phpMyAdmin that is deb 0.2.0, so the order is `./release.sh desktop --release <x.y.z>` and publishing its draft, then `./release.sh valkey mailpit composer phpmyadmin`. For Node and PostgreSQL it is app 1.0.3: `ck-release sign` refuses the first catalog that lists either unless it offers app 1.0.3 or newer. For Adminer it is app 1.0.4, checked on its own: the first catalog that lists `adminer` must offer app 1.0.4 or newer, even though Node and PostgreSQL are already listed.

**Before a runtime release, write its notes:** `catalog/notes/<name>-<version>.txt` (rules in `catalog/notes/README.md`), committed with the version bump. `cargo run -p ck-release --locked -- notes check` checks the folder, and the command refuses a new runtime that has no notes file. The note is signed into the catalog and shown in the window before Update.

A runtime job checks CI (a CI run that failed on its first attempt has its failed jobs re-run once, by the command itself; this goes for the app release too), dispatches the clean build, waits for it, verifies the candidate's release set, dispatches the component's publish workflow and waits for that too (D27: the `release` environment has no required reviewers, so nothing pauses in the GitHub UI; `RELEASE_GATE=armed` is the standing switch), prepares the catalog payload with the notes, **signs and uploads it with the default key A** (D28: `~/.ck-dev-keys/ck-catalog-key-a.pem`, passphrase-free), dispatches the final `Catalog check · mode=run`, waits for it, then commits the two catalog files and the rewritten `RELEASES.md` (`chore(catalog): catalog sequence N (…)`) and pushes them to `main`. `RELEASES.md` lists every published release; do not edit it. `--build-only` stops once the candidate is built and checked. Without a passphrase-free default key it stops at the printed sign block and waits for your offline sign, continuing on its own the moment the signed envelope lands.

**Commit and push (D41).** The command pushes only as a fast-forward, never forced, from a checkout on `main` at the commit the catalog was prepared at, with no other change and an origin that is this repository on GitHub, and while no other runtime job has a candidate waiting to be published. `RELEASES.md` must be a tracked file (the repository ships a placeholder); an untracked one stops the command. Otherwise it stops and prints the two commands; run the same command again afterwards and it finds the catalog on `main`.

**Several runtimes at once.** Two or more runtime jobs in one command (`./release.sh php 8.5 nginx`, `./release.sh valkey mailpit`) run the checks of all, every build and every publish, then each catalog step in turn. It stops at the first failure and says what was released and what is left; the same command resumes, and a runtime already released is skipped. `--build-only`, `--retry` and `--restart` go with one job at a time.

**The app release.** `./release.sh desktop --release <x.y.z>` (runbook in [build/deb](../build/deb/README.md)) makes and pushes the version commit, builds the draft, waits for your Publish click, checks the published release, then builds the catalog with `--app`, signs, uploads, checks, commits and pushes. Every later catalog job keeps the `app` entry as signed. `re-sign` and `--full` download the published `v<version>` release again, and the version and package must be unchanged (only the notes may change).

The new payload is one sequence higher than the served one. Each archive the job downloads (all of them for `re-sign` and `--full`) is attested against the workflow that published it: `php-*` against `php-publish.yml`, `nginx-*` against `nginx-publish.yml`, `mysql-*` against `mysql-publish.yml`, `valkey-*` against `valkey-publish.yml`, `postgresql-*` against `postgresql-publish.yml`, and the repacked runtimes (`mailpit-*`, `composer-*`, `phpmyadmin-*`, `adminer-*` and `node-*`) against `repack-publish.yml`. A runtime's signer is permanent once its first release is published. `withdraw` leaves a version out of the next catalog and `restore` signs it back from its still-published release; neither deletes a release.

- **Withdraw:** the last version of a name (PHP: of a line; Node: of a major) goes only with `--last`. So does the last one that carries an active platform of `catalog/platforms.json`: withdrawing the only PHP 8.5 with a macOS archive while macOS is active needs `--last`, even with a Linux-only 8.5 left. A platform the withdrawn version does not carry is not counted.
- **Withdraw app:** `./release.sh withdraw app <x.y.z>` signs the next catalog without the app entry, so windows that refresh stop offering it. It is not a kill switch: until it expires, an older signed catalog at or above the compiled floor that still lists the entry passes the root helper's checks, and an install already done stays installed. A bad app release is replaced by a newer one.
- **Restore:** only a version that a signed catalog committed on `main` listed can come back, and only as it was listed (owner, 2026-12-11). The command reads `catalog/catalog-v1.json` at each commit of `main`'s history (read-only git), keeps only envelopes that verify under the compiled keys (`ck-release verify`, which also refuses an expired one), and takes the newest one that lists the tag. The rebuilt entry must equal that listing: the url, sha256 and size of every archive, none more or less. A version that was never listed gets a normal release instead. Because `verify` refuses an expired envelope, a version whose last listing has expired (90 days after its signing) can no longer be restored either; release it again as a new version.
- **The switch after a build:** a runtime job re-reads `catalog/platforms.json` before it takes the catalog. If the switch changed since the build, it stops with "the platform switch changed after this build" and leaves the catalog free, so re-signs and other jobs keep working. The release is published by then, so `--restart` is refused: put `catalog/platforms.json` back and run the same command again.

Run the same command again to resume at any phase. After a failed build, publish, desktop build or catalog check, `--retry` dispatches again; `--restart` archives the job's state and starts over (refused while a publish or desktop build runs, for ten minutes after a publish request that no run carries yet, once anything is published, and once a catalog operation is signed). State is one file per job in `~/ck-release-work/jobs/`; an old `release-state.json` archives itself. The highest sequence signed on this computer is kept in `~/ck-release-work/highest-signed-sequence`, and a catalog below it is not uploaded, because apps refuse it. Only one command works on a job at a time; a second one on the same job is refused.

**Never upload `catalog-v1.json` by hand while a job sits at `catalog-signed`** (`./release.sh status` shows it). That job takes a missing served catalog for its own failed upload. Finish it with its own command instead.

The command does **not** create, publish, edit or delete a release, and does not test from the app. Those stay owner-only. Its git writes are the two kinds of commit above. The phases are covered by `catalog/tests/release-selftest.sh` (stubbed `gh`), which CI runs on every push except a catalog-only one. The detailed runbook below is the fallback when a phase needs manual recovery.

## Publishing and signing: the owner's runbook

**Ground rules:**

- **Tags cannot be reused.** Once immutable releases are on, a published runtime release can never be changed, and the tag of a deleted one can never be used again. So:
  - Publishing creates the tags last, after every check passed.
  - Never delete, edit or re-upload a published runtime release. A bad build gets a new dated version (see "A dated release") instead.
- **The private keys never enter the repository, CI, or logs.** Key A lives passphrase-free at `~/.ck-dev-keys/ck-catalog-key-a.pem` (D28, amends D25's "always encrypted": the owner chose a passphrase-free local key so the release command can sign unattended; the cloud copies stay passphrase-encrypted). It stays **outside every repository** — never move it into one, and never list it in any `.gitignore`-protected folder; agents never read or copy it. `sign` and `key check` still refuse to run when `CI` or `GITHUB_ACTIONS` is set.
- **Where to run:** from the repository root, with `gh` signed in as the owner. `sign` and `key check` run on Linux and macOS only, and refuse when `CI` or `GITHUB_ACTIONS` is set.
- **OpenSSL 3** (`openssl version`). On macOS the system `openssl` is LibreSSL, which may not make Ed25519 keys. Homebrew's `openssl@3` does.
- **The tool that touches a key is built from `main` as published.** Before step 7 and every re-signing, before anything writes to `catalog/`:

  ```bash
  git fetch origin
  git status --porcelain                                  # must print nothing
  git rev-parse HEAD origin/main                          # the two lines must be equal
  cargo build -q --locked -p ck-release
  ```

  Then call the built binary, `./target/debug/ck-release`, never `cargo run`: nothing is rebuilt between the check and the key, and no build output mixes with the passphrase prompt.

- **`gh` 2.51 or later** (`gh --version`) for `gh attestation verify --signer-workflow` in step 7. Older versions lack the flag (2.49 and 2.50 lack `--signer-workflow`; 2.48 has no `attestation` at all), so update `gh` first.

### Before the push

Steps A to D can be done at any time, in any order. Then E (commit locally, no push), F (check the keys) and G (push), in that order. The public keys must be compiled in before E.

**A. Repository settings.**

1. Under Settings → Actions → General, set the approval for fork pull request workflows to "Require approval for all outside collaborators".
2. Under Settings → Rules → Rulesets, add a branch ruleset:
   - Target: the default branch (`main`).
   - Enforcement: Active, with an empty bypass list.
   - Rules: "Restrict deletions" and "Block force pushes".
3. Optional: under Settings → Actions → General, require actions to be pinned to a full-length commit SHA. Every workflow here already pins by SHA.

**B. The `release` environment.** It **must exist before the first publish run**: a job that names a missing environment creates it with no protection, and would then publish with no `RELEASE_GATE` check. Under Settings → Environments, add `release` with:

- **Required reviewers:** none (D27, 2026-12-01: publishing runs with no UI approval; a lingering reviewer would stall the publish job for its whole timeout, so the release command refuses to start with one present).
- **Deployment branches and tags:** selected branches only, `main`.
- **"Allow administrators to bypass configured protection rules":** off.
- **Secrets:** none.
- **Environment variables:** exactly one, `RELEASE_GATE` with the value `armed`. Add it under this environment's own "Environment variables", never as a repository or organization variable.

Why the variable: the `publish` job refuses to run unless `RELEASE_GATE` is exactly `armed`. A job that names a missing environment creates it with no protection, so without the variable a deleted or never-created `release` environment would publish with no gate at all. The variable exists only inside the protected environment, so the job fails closed instead. A job also sees repository and organization variables of the same name, which is why it must never be set at those levels. To stop publishing, set the variable to anything but `armed`.

Check the environment right before every publish:

```bash
gh api repos/ckm-php/ckm-dev/environments/release \
  --jq '{name, protection_rules, deployment_branch_policy}'
gh variable list -e release -R ckm-php/ckm-dev   # must list RELEASE_GATE  armed
gh variable list -R ckm-php/ckm-dev              # must not list RELEASE_GATE
gh variable list -o ckm-php                      # organizations only: must not list RELEASE_GATE
```

- An error (404) means the environment does not exist: stop and create it.
- The output must show no `required_reviewers` rule (D27), and a branch policy that is not `null`.
- The API does not show the administrator bypass. Confirm it is off under Settings → Environments → `release`.

**C. The catalog release, then immutability.** First check under Settings → General → Releases that release immutability is still **off**. Then:

```bash
gh release create catalog-v1 -R ckm-php/ckm-dev --target main --latest=false \
  --title "Runtime catalog (schema 1)" --notes "Signed runtime catalog for CK Dev."
mkdir -p ~/ck-release-work
printf 'ck-dev transport probe\n' > ~/ck-release-work/transport-probe.txt
gh release upload catalog-v1 ~/ck-release-work/transport-probe.txt -R ckm-php/ckm-dev
gh release view catalog-v1 -R ckm-php/ckm-dev --json assets --jq '.assets[].name'   # transport-probe.txt
```

Only then turn on release immutability (Settings → General → Releases). Right after, upload the probe again:

```bash
gh release upload catalog-v1 ~/ck-release-work/transport-probe.txt -R ckm-php/ckm-dev --clobber
```

It must succeed. If it is refused, the catalog release became immutable: stop, and ask before pushing anything, because the catalog's URL is compiled into the app.

- Immutability applies only to releases published after it is turned on. So `catalog-v1` stays replaceable: later steps upload `catalog-v1.json` to it and delete the probe. Every runtime release published from then on is locked.
- The catalog's protection is its signature, not immutability.
- Never delete the `catalog-v1` release or its tag, because its URL is compiled into the app.
- If a later upload to `catalog-v1` is ever refused as immutable, stop and ask: moving the catalog to another tag needs a new app build.

**D. Key ceremony (once).** Run it with no AI session open.

1. **Make a passphrase** with your password manager's generator: a **6-word** generated passphrase (preferred, because you can type it), or 20 or more random characters. Never choose one yourself. Store it in the password manager before you go on.
2. Make key A. The key is created in memory and encrypted on its way to the file (PBKDF2-SHA256 with 600,000 iterations), so the unencrypted key never touches the disk. The `[ ! -e … ] &&` guard stops a re-run from destroying an existing key, because `-out` empties the file before it asks for the passphrase:

   ```bash
   umask 077
   mkdir -p ~/.ck-dev-keys
   [ ! -e ~/.ck-dev-keys/ck-catalog-key-a.pem ] && openssl genpkey -algorithm ed25519 | \
     openssl pkcs8 -topk8 -v2 aes-256-cbc -iter 600000 -out ~/.ck-dev-keys/ck-catalog-key-a.pem
   # asks for the passphrase twice (from the terminal): paste the generated one
   head -n 1 ~/.ck-dev-keys/ck-catalog-key-a.pem
   # must print -----BEGIN ENCRYPTED PRIVATE KEY-----
   openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem -passin pass: -noout
   # must FAIL ("bad decrypt"): an empty passphrase must be refused
   openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem -pubout | \
     openssl pkey -pubin -outform DER | tail -c 32 | xxd -p -c 32
   # asks for the passphrase: TYPE it by hand, then it prints 64 hex characters: key A's public line
   ```

   - **Paste** at the two encryption prompts with the terminal's real paste key: Ctrl+Shift+V in a Linux terminal, Cmd+V on macOS. Never Ctrl+V: it can insert nothing or a stray character, and the prompt shows nothing either way.
   - **Type** the passphrase by hand at the public-key command's prompt. Do not paste it there. If the typed passphrase is refused, the paste failed and the key is locked with the wrong passphrase: `rm -f ~/.ck-dev-keys/ck-catalog-key-a.pem` and redo the key from the start.
   - **The empty-passphrase check** (`-passin pass:`) uses an empty literal on purpose; it carries no secret. Good: it prints errors and exits non-zero. Bad: it prints nothing and exits 0, which means the key was encrypted with an empty passphrase: delete the file and redo. This does not catch every bad paste (a stray character such as `\r` is not empty), which is why the hand-typed step matters.
   - **Ground rule:** never put the real passphrase in `-pass`, `-passout` or `-passin` arguments.
   - Without `xxd`, use `od -An -tx1 | tr -d ' \n'; echo` in its place.
   - Type the public-key line exactly as shown. With `-pubin` the second `openssl pkey` only ever writes a public key, so a wrong passphrase or a missing `-pubout` prints an error and no hex. Never send hex from any other command: it could be the private key.
   - If the two passphrases differed, `pkcs8` stops with an error. Delete the file it may have left (`rm -f ~/.ck-dev-keys/ck-catalog-key-a.pem`) and run the command again.

3. Do the same for key B with its own generated passphrase: in every command change the file name to `~/.ck-dev-keys/ck-catalog-key-b.pem` (the guard then tests `-e` on that file).
4. Copy both encrypted `.pem` files to your cloud drive.
5. Delete key B from the PC (`rm ~/.ck-dev-keys/ck-catalog-key-b.pem`), so the cloud keeps the only copy of the backup.
6. Send the two public lines, labelled A and B. They are public; the `.pem` files and the passphrases are not.

**If you already ran an older step D** (`openssl genpkey -algorithm ed25519 -aes-256-cbc -out …`): that form protects the key with only 2,048 PBKDF2 iterations. Check a key file with:

```bash
openssl asn1parse -in ~/.ck-dev-keys/ck-catalog-key-a.pem | grep INTEGER
```

The iteration count is printed in hex: `:0800` is 2,048 (the old form), and `:0927C0` is 600,000 (the form above). The public keys are not compiled in yet, so replacing old keys costs nothing: make new keys A and B with the steps above, send the new public lines, and delete every old `.pem` file, on the PC and in the cloud drive, including the drive's version history and trash.

**E. Commit locally (no push yet).** The one commit holds the publish workflow, offline signing, the release keys and the round-9 fixes. Make it now, and check the tree is clean:

```bash
git status --porcelain     # must print nothing
```

**F. Check the keys,** after they are compiled into `RELEASE_KEYS`, the gate passes and the commit from E exists. Again, no AI session open. Build from that commit and use the binary:

```bash
cargo build -q --locked -p ck-release
openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem | ./target/debug/ck-release key check --key -
```

- It prints three lines: `public_key`, `key_id` and `trust`.
- `public_key` must equal the line you sent, and `trust` must read `compiled release key`.
- If `public_key` differs from the line you sent, destroy that key (the `.pem` file and every copy of it) and redo step D for it. Never send a line again for a key that already exists. Then change the keys and amend or redo the commit from E before any push.
- The command exits 0 either way, so read the `trust` line.
- Note each key's `key_id`: every envelope names the key that signed it by this id.
- Do the same for key B, from its cloud copy (`openssl pkey -in <path of the cloud copy>`).

**G. Push once.** Only after F passed for both keys. Pushing starts CI only; the full PHP build is a manual dispatch. Nothing publishes by itself.

### After the push

**1. Wait for CI green.** CI of the pushed commit must pass (`gh run list -R ckm-php/ckm-dev -L 10`). CI includes the cheap PHP script lint and self-tests. If anything is red, fix it first; nothing below runs on a red commit.

**2. Probe.** This is the first real TLS handshake on each OS, the first GitHub redirect, and the strict URL parser on GitHub's real `Location`.

```bash
gh workflow run "Catalog check" -R ckm-php/ckm-dev -f mode=probe
```

- It runs on the active OSes of `platforms.json` (Linux today, D37). A manual `windows=true` run adds Windows.
- `probe` works only while `transport-probe.txt` is on the `catalog-v1` release (until step 7).
- A manual dispatch defaults to `run`; pass `-f mode=probe` or `-f mode=fetch` for the others.
- The weekly run of the same workflow is independent of this push. It stays red until the first catalog is uploaded; that is expected.

**3. Clean candidate.** Pass all three inputs:

```bash
gh workflow run "PHP build" -R ckm-php/ckm-dev --ref main \
  -f clean=true -f lines='8.5' -f oses='linux'
gh run list -R ckm-php/ckm-dev --workflow php-build.yml --event workflow_dispatch -L 3 \
  --json databaseId,headSha,status,conclusion
```

- A clean build takes exactly the active OSes of `catalog/platforms.json` (D37): `oses='linux'` now, and any other value is refused. Build only 8.5 for this candidate; a PHP 7.4 release already exists and must not be republished.
- A clean run restores no cache, so it takes longer than a test run, and nothing cancels it.
- Note its run id (`databaseId`) and commit (`headSha`). The commit must be `main`'s current head.
- **From now until the publish run, push nothing to `main`.** Publishing requires the candidate's commit to be `main`'s head. A push in between means a new candidate.
- **Publish within 7 days.** The candidate's files are kept for 7 days.

**4. Your manual checks.** Download the candidate's release set into a new, empty folder:

```bash
gh run download <run id> -R ckm-php/ckm-dev -n release-set -D ~/ck-release-work/candidate
```

- It holds one folder per tag, each with the archives, their descriptors and `SHA256SUMS`.
- Unpack each archive into a new folder of its own and run `bin/php -v` there:
  - the macOS archives on a Mac without Homebrew;
  - the Linux archives on a Linux that is not Ubuntu.
- These are downloaded binaries, so use a throwaway folder, account or VM.
- Keep the hashes (`sha256sum` or `shasum -a 256`) for step 5.

**5. Publish.** First run the environment check from step B. Then confirm that release immutability is on: Settings → General → Releases shows "Enable release immutability" selected. A release published while it is off stays changeable for good. The API gives the same answer: `gh api repos/ckm-php/ckm-dev/immutable-releases` prints `"enabled": true`, and a 404 means it is off. Then:

```bash
gh workflow run "PHP publish" -R ckm-php/ckm-dev -f run_id=<run id> -f commit=<headSha, 40 hex>
```

1. The `prepare` job checks, with read-only permissions and before anything is created:
   - that the candidate is a clean, successful "PHP build" dispatch on `main` at this commit;
   - that each archive matches its descriptor and `SHA256SUMS`, and each version is the manifest's, with every active platform and no other;
   - that no release or tag of those versions exists.

   It writes a summary of tags, files, sizes and SHA256 hashes. Compare the hashes with the files you checked.

2. The run then waits at `publish`. In the run's page, choose "Review deployments", then `release`, then "Approve and deploy". Reject it if anything differs.
   - While the job runs, no one should create the candidate's tags or edit or publish its drafts. GitHub does not provide an atomic check-and-publish operation.
3. `publish` then works in two phases:
   - It first refuses unless the `release` environment holds `RELEASE_GATE=armed` (step B).
   - It attests each archive in Sigstore's public log, signed by this workflow (`php-publish.yml`) for these exact files, and creates each release as a draft at the commit. It uploads the files, downloads them again and compares them byte for byte.
   - Only then does it publish the drafts. It checks each draft's verified asset list again before publishing and checks each new tag's commit before publishing the next draft. **This uses up the `-ck1` tags.**
4. Check: `gh release list -R ckm-php/ckm-dev`.
5. Each release names its attestation. `gh attestation verify <archive> --repo ckm-php/ckm-dev --signer-workflow ckm-php/ckm-dev/.github/workflows/php-publish.yml` (`gh` 2.51 or later) checks a downloaded archive against it. Step 7 runs it on every archive.

**6. If publishing fails.**

- **"Check the release environment" refused:** the `release` environment is missing or lacks `RELEASE_GATE=armed`. Nothing was created. Fix the environment (step B), then dispatch "PHP publish" again.
- **In `prepare`:** nothing was created. Fix the cause, then dispatch "PHP publish" again for the same candidate (still at `main`'s head and within 7 days).
- **In `publish`, before "Publish the drafts":** no tag exists yet. The job reports the releases it can identify, but never deletes them.
  - Check Releases for leftovers even if the report is empty. GitHub can create a draft without returning its ID, and it may have an `untagged-…` URL. Delete only an affected release that is still marked **Draft**.
  - Then dispatch "PHP publish" again. Use a new dispatch rather than "Re-run jobs", so `prepare`'s checks run again.
- **During "Publish the drafts":** check the summary and the Releases page for versions already published.
  - Those releases are final. Never delete, edit or re-upload them.
  - Check for leftover drafts and delete them by hand only if still marked **Draft**.
  - The same candidate cannot be published again, because `prepare` refuses a set when any of its tags exists. Build a new clean candidate with only the missing lines (for example `-f lines='8.5'`, still with `-f oses='linux macos'`), then repeat steps 4 and 5 for it. It is a new build, so check it again.

**7. Payload, sign, upload.** The release command does all of this with the default key A (D28); this step is the manual fallback and the recovery path.

- The releases folder must be new and empty, and must hold only the release folders the catalog lists.
- Run the commands one at a time, and stop at the first one that fails. A failed check, `sign` or `verify` must never be followed by the upload or by deleting the probe.

First, the checkout and the tool (ground rules): `git fetch origin`, `git status --porcelain` prints nothing, `git rev-parse HEAD origin/main` prints two equal lines, then `cargo build -q --locked -p ck-release`. Then download the releases and check where each archive came from:

```bash
mkdir -p ~/ck-release-work && mkdir ~/ck-release-work/releases
gh release download php-8.5.13-ck1 -R ckm-php/ckm-dev -D ~/ck-release-work/releases/php-8.5.13-ck1
( set -e; n=0
  for f in ~/ck-release-work/releases/*/*.tar.gz; do
    gh attestation verify "$f" --repo ckm-php/ckm-dev \
      --signer-workflow ckm-php/ckm-dev/.github/workflows/php-publish.yml
    n=$((n+1))
  done
  test "$n" -eq 2
  echo "all $n archives verified" )
```

It must end with `all 2 archives verified`. Any failure stops it with a non-zero exit and no such line; stop there. Then build the payload and compare its hashes with what you approved:

```bash
./target/debug/ck-release payload build --releases ~/ck-release-work/releases \
  --sequence 1 --expires <about 90 days ahead, such as 2027-02-17T00:00:00Z> --out catalog/payload-v1.json
git status --porcelain     # only catalog/payload-v1.json
jq -e '
  .sequence == 1 and
  (.runtimes | length == 1) and
  (.runtimes[0] | .name == "php" and .version == "8.5.13-ck1" and
    ([.artifacts[] | "\(.os)/\(.arch)"] | sort == ["linux/x86_64", "macos/aarch64"]))   # the first catalog; a Linux-only release lists just linux/x86_64
' catalog/payload-v1.json
jq -r '.runtimes[].artifacts[] | "\(.sha256)  \(.url | split("/") | last)"' catalog/payload-v1.json
```

Each hash must equal the one for the same file in the publish run's summary (the `prepare` job's table, which you compared with your own checks in steps 4 and 5). Then:

```bash
./target/debug/ck-release assets verify --payload catalog/payload-v1.json --releases ~/ck-release-work/releases
./target/debug/ck-release sign --payload catalog/payload-v1.json --first --out catalog/catalog-v1.json
./target/debug/ck-release verify catalog/catalog-v1.json --payload catalog/payload-v1.json
gh release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev
gh release download catalog-v1 -R ckm-php/ckm-dev -p catalog-v1.json -O - | cmp - catalog/catalog-v1.json
gh release delete-asset catalog-v1 transport-probe.txt -R ckm-php/ckm-dev -y
```

- **The expiry,** 90 days from today at midnight UTC:
  - Linux: `date -u -d '+90 days' +%Y-%m-%dT00:00:00Z`
  - macOS: `date -u -v+90d +%Y-%m-%dT00:00:00Z`
- **`payload build`** measures every archive and checks it against its descriptor and `SHA256SUMS`. It refuses a stray file or folder.
- **`assets verify`** prints `ok: 2 artifacts match the release files`. It is mandatory: never sign a payload it did not pass.
- **Read `catalog/payload-v1.json` before signing.** It must contain only PHP `8.5.13-ck1` with two artifacts, Linux x86_64 and macOS arm64, both under `https://github.com/ckm-php/ckm-dev/releases/download/`.
- **`sign`** (no `--key` reads the default key A, D28; `--key -` with an `openssl pkey` pipe remains for an encrypted key) writes nothing unless every rule passes:
  - the payload is in canonical form, and its URLs are exactly where `payload build` puts them;
  - the expiry is 7 to 100 days ahead;
  - the sequence is at least the compiled `MIN_SEQUENCE`;
  - with `--first`, the output does not exist yet;
  - the new envelope verifies under the compiled keys.

  It prints `key_id` (key A's), `sequence`, `expires`, `runtimes` and `artifacts`. `verify` prints the same lines, from the compiled keys only.

- **The `cmp` line** prints nothing when the uploaded file equals yours.

**8. Full check.**

```bash
gh workflow run "Catalog check" -R ckm-php/ckm-dev -f mode=run
```

On Linux and macOS it fetches and verifies the catalog, installs each PHP into a temporary isolated profile, and runs `php -v` and the smoke script. On Windows it fetches and verifies only, since there is no Windows PHP yet.

**9. Data-only commit.** Commit `catalog/payload-v1.json` and `catalog/catalog-v1.json` alone:

```text
chore(catalog): catalog sequence 1 (php 8.5.13-ck1)
```

Push it only after publishing is complete: it moves `main`'s head, so any later publish needs a new candidate anyway.

### Re-signing (at least every 60 days)

Re-sign at least every 60 days (a catalog lives 90), whenever the weekly check fails, and to add or remove a version. A new runtime version is first published with steps 3 to 6.

1. **Check the checkout and build the tool,** as in the ground rules: after `git fetch origin`, `git status --porcelain` prints nothing and `git rev-parse HEAD origin/main` prints two equal lines; then `cargo build -q --locked -p ck-release`.
2. **Check the previous envelope.** The local copy must be what is published:

   ```bash
   gh release download catalog-v1 -R ckm-php/ckm-dev -p catalog-v1.json -O - | cmp - catalog/catalog-v1.json
   jq .sequence catalog/payload-v1.json   # the current sequence, n
   ```

   `verify` also prints the sequence, but it refuses a catalog that has already expired.

3. **Download the releases** the new catalog lists into a new, empty folder: every release in the current payload, plus any newly published one.

   ```bash
   jq -r '.runtimes[] | "\(.name)-\(.version)"' catalog/payload-v1.json | sort -u
   ```

   **If the payload has an `app` entry** (`jq -r '.app.version // empty' catalog/payload-v1.json` prints a version), download that app release too, into a folder of its own **outside** the releases folder, and check where its deb came from. Building without it silently drops the entry:

   ```bash
   gh release download v<app version> -R ckm-php/ckm-dev -D ~/ck-release-work/app/v<app version>
   gh attestation verify ~/ck-release-work/app/v<app version>/ck-dev_<app version>_amd64.deb --repo ckm-php/ckm-dev \
     --signer-workflow ckm-php/ckm-dev/.github/workflows/desktop-build.yml
   ```

4. **Check and build the payload,** as in step 7: `gh attestation verify` on every archive, then `payload build` with `--sequence <n+1>` and a new expiry about 90 days ahead, then the hash comparison (for a newly published version, against its publish run's summary), then `assets verify`. Give `payload build` `--notes catalog/notes`, and, when there is an `app` entry, also `--app ~/ck-release-work/app/v<app version>` to both `payload build` and `assets verify`. `git diff catalog/payload-v1.json` must show only the sequence and the expiry, plus any versions you meant to add or remove.

5. **Sign against the previous envelope,** which is overwritten atomically:

   ```bash
   openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem | \
     ./target/debug/ck-release sign --payload catalog/payload-v1.json --key - \
       --previous catalog/catalog-v1.json --out catalog/catalog-v1.json
   ./target/debug/ck-release verify catalog/catalog-v1.json --payload catalog/payload-v1.json
   ```

6. **Replace the published file,** then check it:

   ```bash
   gh release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev --clobber
   gh release download catalog-v1 -R ckm-php/ckm-dev -p catalog-v1.json -O - | cmp - catalog/catalog-v1.json
   ```

   The file may be missing for a moment during the replace. Installed runtimes keep working, but `ck install` returns a refresh failure rather than falling back to the cached catalog; the cache is left on disk for a later caller that explicitly uses it.

7. **Finish:** dispatch "Catalog check" with `mode=run`, then make the data-only commit `chore(catalog): catalog sequence <n+1>` (by hand only in this manual recovery path; `release.sh` makes and pushes it itself, D41).

### The weekly check

- "Catalog check" runs every Monday at 06:17 UTC in `run` mode (`fetch` on Windows).
- It fails on any fetch, verify or install error, and when fewer than 21 days of the catalog's lifetime are left (`CK_PUBLISHED_MIN_DAYS`). A red weekly run means: re-sign now.
- GitHub turns off scheduled workflows in a public repository after 60 days with no activity. The re-signing commits keep it on; if it was turned off, turn it on again on the Actions page.

### Keys: rotation, loss and compromise

Key A signs; key B waits in the cloud. Both public keys are compiled into every app, so the app accepts either one without an update.

- **Switch to key B** (A is lost, its passphrase is forgotten, or A is retired):
  1. Sign the next catalog with B, at a higher sequence as always. Use the cloud copy, or a copy in a private folder (`umask 077`) that you delete afterwards.
  2. In the next app release:
     - remove A from `RELEASE_KEYS`;
     - add a new backup key from a new ceremony (step D);
     - raise `MIN_SEQUENCE` to the sequence of the first catalog signed with B.
  3. B becomes the primary, kept on the PC and in the cloud. The new key is the cloud-only backup.
- **A leaked encrypted file** is harmless only while its passphrase stays strong and secret. Still switch keys when convenient.
- **A compromised key** (both the file and its passphrase exposed):
  1. Sign and publish a new catalog with the other key at once.
  2. Release an app without the compromised key, as above.
  3. Review who can write to this repository.
  - Until users update, their app still trusts the old key. A catalog it signs reaches them only through this repository's `catalog-v1` release, so repository access is the second lock.
  - A leaked key can sign any sequence. If such a catalog was published, apps that took it refuse lower sequences. Read its sequence with `verify` and sign above it.

### At every app release

`./release.sh desktop --release <x.y.z>` does this in its version commit (D41). By hand, raise `MIN_SEQUENCE` in `crates/ck-core/src/catalog/trust.rs` to the sequence of the newest published catalog. Then a fresh install cannot be handed an older catalog. An updated app also stops reading a cached catalog below the new floor: nothing new installs until its next refresh succeeds, while installed versions keep working. `sign` refuses a sequence below the `MIN_SEQUENCE` it was built with, so the app would never refuse a catalog it signed as outdated.

## Checking a release build

`cargo test -p ck-core --release --locked --test release_trust` checks two things. A release build refuses a catalog signed by a throwaway test key. It also refuses plain HTTP to loopback. The test asserts the refusal, not an empty slot, so it keeps passing after the real keys are added.

## Bringing back macOS or Windows (D37)

CI, the weekly catalog check, clean PHP builds, the Nginx build and `release.sh` build only for the OSes listed in `catalog/platforms.json` (`{"schema":1,"active":["linux"]}`). Every **new** release holds exactly the active platforms; releases already in the catalog keep the archives they were published with. A release never gains an archive.

1. Edit `catalog/platforms.json`, for example `"active":["linux","macos"]`. `build/platforms.sh active` must print the list you meant. Check that each runtime supports the OS (`build/platforms.sh runtime php`).
2. Push it. `ci.yml` now gates on the new OS, and the weekly catalog check covers it.
3. The next release of each runtime carries every active platform: `./release.sh php <line>`, `./release.sh nginx` (MySQL, Valkey, Mailpit, Composer, phpMyAdmin, Adminer, Node and PostgreSQL stay Linux only). A release of a version that is already published needs a new version (a new dated `build` or upstream version), as always.
4. The Linux-only tags already in the catalog stay valid. Re-signs, withdraws and other releases keep working while they are listed; they go when a newer version replaces them or you withdraw them as usual (`./release.sh withdraw <name> <version>`).

Order matters:

1. Edit `catalog/platforms.json` only when no release job is between build and catalog (`./release.sh status`).
2. Release each runtime (every PHP line, Nginx, and MySQL, Valkey, Mailpit, Composer or phpMyAdmin where it supports the OS), so each has an archive for the returning OS.
3. Only then re-sign, or rely on the weekly check.

Until step 2 is done, Catalog check on that OS fails with "nothing for this platform". That is by design: `published.rs` stays strict.

To see what a manual Windows check would find first, dispatch `CI` or `Catalog check` with `windows=true`. It never gates a release. There is no such preview for macOS while it is paused.
