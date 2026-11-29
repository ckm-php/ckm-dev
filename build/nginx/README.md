# Nginx runtime build

`Nginx build` builds Linux x86_64 and macOS arm64 from pinned sources. It packages `bin/nginx` and the upstream notices, checks native dependencies and deployment baselines, and installs and runs each packed archive in a temporary profile. The CI contract checks HTTP, FastCGI routing, no static PHP source, and graceful shutdown. It does not publish anything.

The app ships no Nginx binary. On Linux and macOS, the signed catalog supplies `ck install nginx <version>`. If another version is already selected, the install leaves it selected. With the supervisor stopped, `ck update nginx <version>` installs and selects a newer version, `ck use nginx <version>` selects an installed version offline, and `ck uninstall nginx <version>` removes an installed version. Switch to a different version first if uninstalling the selected one with another installed. Windows packaging and HTTPS are outside this build.

## Pin provenance

`catalog/sources.lock.json` records the SHA-256, size, and signature check for both inputs. CI checks size and SHA-256 before extracting; it never refreshes the pins.

- **Nginx 1.30.8:** the detached signature from `nginx.org` verified with Sergey Kandaurov's [official Nginx key](https://nginx.org/keys/pluknet.key), primary fingerprint `D6786CE303D9A9022998DC6CC8464D549AF75C0A`, cross-checked against Arch Linux's packaging.
- **PCRE2 10.49:** the release tarball SHA-256 matches GitHub's published asset digest. Its detached signature verified with signing subkey `BACF71F10404D5761C09D392021DE40BFB63B406`, cryptographically bound to the [upstream-documented](https://github.com/PCRE2Project/pcre2/security) primary `A95536204A3BB489715231282A98E77EB6F24CA8`. The maintainer's GitHub key export established the primary; a public keyserver supplied the signed subkey binding for this one-time check. No keyserver is configured in CI.

For a future refresh, verify the detached signatures with a temporary GnuPG home and check `VALIDSIG` against the independently confirmed upstream primary fingerprint before running `ck-release lock set`. Update `build/nginx/version` for a new package version, or the PCRE2 input in `build.sh` for a dependency bump; a changed package always gets a new build revision or upstream version.

## Owner release sequence

1. On green `main`, dispatch `gh workflow run "Nginx build" -R ckm-php/ckm-dev --ref main`. Wait for both native builds, their runtime contract tests, and the complete-candidate job. Dispatch a fresh run if the candidate fails; the release set requires both platform artifacts from the same attempt.
2. From that same commit, dispatch `gh workflow run "Nginx publish" -R ckm-php/ckm-dev --ref main -f run_id=<candidate-id> -f commit=<full-commit>`. Review the candidate and checksums in the prepare summary before approving the `release` environment job. It attests, verifies the uploaded bytes, and publishes the immutable release.
3. Use the [catalog re-signing steps](../../catalog/README.md#re-signing-at-least-every-60-days), preserving every currently approved runtime and adding `nginx-1.30.8-ck1`. Verify Nginx archives with `--signer-workflow ckm-php/ckm-dev/.github/workflows/nginx-publish.yml` and PHP archives with `php-publish.yml`. Compare the new archive hashes with the prepare summary. Sign with the prior envelope (`--previous`) and a higher sequence. The PHP conductor does not build or publish Nginx.
4. After offline signing and upload, run `Catalog check` with `mode=run` to verify the published catalog and install its artifacts. The candidate build is where the Nginx runtime itself is started and stopped.
