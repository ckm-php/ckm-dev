# Nginx runtime build

`Nginx build` builds the active platforms of `catalog/platforms.json` (Linux x86_64 today, D37; macOS arm64 when it is active) from pinned sources. It packages `bin/nginx` and the upstream notices, checks native dependencies and deployment baselines, and installs and runs each packed archive in a temporary profile. The CI contract checks HTTP, FastCGI routing, no static PHP source, and graceful shutdown. It does not publish anything.

The app ships no Nginx binary. On Linux and macOS, the signed catalog supplies `ck install nginx <version>`. If another version is already selected, the install leaves it selected. With the supervisor stopped, `ck update nginx <version>` installs and selects a newer version, `ck use nginx <version>` selects an installed version offline, and `ck uninstall nginx <version>` removes an installed version. Switch to a different version first if uninstalling the selected one with another installed. Windows packaging and HTTPS are outside this build.

## Pin provenance

`catalog/sources.lock.json` records the SHA-256, size, and signature check for both inputs. CI checks size and SHA-256 before extracting; it never refreshes the pins.

- **Nginx 1.30.8:** the detached signature from `nginx.org` verified with Sergey Kandaurov's [official Nginx key](https://nginx.org/keys/pluknet.key), primary fingerprint `D6786CE303D9A9022998DC6CC8464D549AF75C0A`, cross-checked against Arch Linux's packaging.
- **PCRE2 10.49:** the release tarball SHA-256 matches GitHub's published asset digest. Its detached signature verified with signing subkey `BACF71F10404D5761C09D392021DE40BFB63B406`, cryptographically bound to the [upstream-documented](https://github.com/PCRE2Project/pcre2/security) primary `A95536204A3BB489715231282A98E77EB6F24CA8`. The maintainer's GitHub key export established the primary; a public keyserver supplied the signed subkey binding for this one-time check. No keyserver is configured in CI.

For a future refresh, verify the detached signatures with a temporary GnuPG home and check `VALIDSIG` against the independently confirmed upstream primary fingerprint before running `ck-release lock set`. Update `build/nginx/version` for a new package version, or the PCRE2 input in `build.sh` for a dependency bump; a changed package always gets a new version: write what `ck-release version next nginx` prints into `build/nginx/version` (for a new upstream, write its number there first).

## Owner release sequence

1. On green `main`, write `catalog/notes/nginx-<version>.txt`, then run `./release.sh nginx`. It checks CI, dispatches the clean `Nginx build` (the active platforms, real runtime smoke included), waits for it, verifies the candidate's release set, dispatches `Nginx publish` and waits for that too (D27: no UI approval; review the printed hashes while it runs), prepares the catalog payload with the notes (only its own release is measured; `--full` measures all), signs and uploads it with the default key A (D28), runs the catalog check, then commits the two catalog files and `RELEASES.md` and pushes them to `main` (fast-forward only; D41) — one command end to end. Without a passphrase-free default key it stops at the printed sign block and waits for it instead.
2. The command downloads and attests only the new Nginx release and carries every other entry from the served catalog; `--full` measures and attests the whole published set, each archive against its own publish workflow.
3. The command dispatches `Catalog check · mode=run` and, when it is green and only the catalog files changed, commits and pushes them with `RELEASES.md` (otherwise it stops and prints the commands). PHP archives attest against `php-publish.yml`; Nginx archives against `nginx-publish.yml`. For manual recovery, the owner runbook in [`catalog/README.md`](../../catalog/README.md) remains the fallback.
