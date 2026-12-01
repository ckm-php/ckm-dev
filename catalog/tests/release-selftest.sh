#!/usr/bin/env bash
# The release conductor's self-test. It runs catalog/release.sh end to end
# against stubbed gh, git, cargo and ck-release binaries, in a sandbox repo
# and state folder: no network, no dispatch, no key, no real GitHub.
#
# The stubs answer only the exact calls the conductor makes and record every
# call in a log, so the test asserts both the flow (what was dispatched, with
# which arguments) and the gates (where it stops for the owner, and what
# cannot pass without the owner's action).
set -euo pipefail

TESTS_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO_ROOT=$(cd "$TESTS_DIR/../.." && pwd -P)
CONDUCTOR="$REPO_ROOT/catalog/release.sh"

work=$(mktemp -d "${TMPDIR:-/tmp}/ck-release-selftest.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

bin="$work/bin"
repo="$work/repo"
state="$work/state"
counts="$work/counts"
log="$work/gh.log"
published="$work/published-catalog.json"

FAKE_HEAD=1111111111111111111111111111111111111111
OTHER_HEAD=2222222222222222222222222222222222222222
PHP_TAG='php-8.5.14-ck1'
NGINX_TAG='nginx-1.31.0-ck1'
MYSQL_TAG='mysql-8.4.13.1-ck1'
export FAKE_HEAD PHP_TAG NGINX_TAG MYSQL_TAG
export GH_LOG="$log" GH_COUNT_DIR="$counts"

ok_count=0
fail_count=0

ok() {
  ok_count=$((ok_count + 1))
  printf 'ok - %s\n' "$1"
}

bad() {
  fail_count=$((fail_count + 1))
  printf 'release-selftest: FAILED: %s\n' "$1" >&2
}

assert_contains() { # <label> <haystack> <needle>
  if [[ $2 == *$3* ]]; then
    ok "$1"
  else
    bad "$1 (missing: $3)"
  fi
}

assert_equals() { # <label> <actual> <expected>
  if [[ $2 == "$3" ]]; then
    ok "$1"
  else
    bad "$1 (got: $2, want: $3)"
  fi
}

assert_state() { # <label> <jq filter> <expected>
  assert_equals "$1" "$(jq -r "$2" "$state/release-state.json")" "$3"
}

assert_log() { # <label> <needle>
  assert_contains "$1" "$(cat "$log")" "$2"
}

assert_log_absent() { # <label> <needle>
  if [[ $(cat "$log") == *$2* ]]; then
    bad "$1 (unexpected: $2)"
  else
    ok "$1"
  fi
}

run_conductor() { # sets OUT and STATUS; the stubs come from PATH
  OUT=$( (cd "$repo" && bash "$CONDUCTOR" "$@") 2>&1 ) && STATUS=0 || STATUS=$?
}

# Runs the conductor expecting success.
must_pass() { # <label> <args...>
  local label=$1
  shift
  run_conductor "$@"
  if [[ $STATUS == 0 ]]; then
    ok "$label"
  else
    bad "$label (exit $STATUS)
$OUT"
  fi
}

# Runs the conductor expecting a refusal that names <needle>.
must_refuse() { # <label> <needle> <args...>
  local label=$1 needle=$2
  shift 2
  run_conductor "$@"
  if [[ $STATUS != 0 && $OUT == *$needle* ]]; then
    ok "$label"
  else
    bad "$label (exit $STATUS, wanted a refusal naming: $needle)
$OUT"
  fi
}

# ---------------------------------------------------------------- stubs

write_stubs() {
  mkdir -p "$bin" "$counts"

  cat >"$bin/gh" <<'STUB'
#!/usr/bin/env bash
# Stubbed gh for the release-conductor self-test. Answers only the exact
# calls catalog/release.sh makes, and records each one in $GH_LOG.
set -u

log() { printf '%s\n' "$*" >>"$GH_LOG"; }

# materialize <dest> <tag>: one fake release folder, with the platform set
# the runtime ships: two archives, or MySQL's one (D26: Linux only).
materialize() {
  local dest=$1 tag=$2 platform stem
  local platforms='linux-x86_64 macos-aarch64'
  case $tag in mysql-*) platforms='linux-x86_64' ;; esac
  mkdir -p "$dest"
  for platform in $platforms; do
    stem="$tag-$platform"
    printf 'fake archive %s %s\n' "$tag" "$platform" >"$dest/$stem.tar.gz"
    printf '{"file":"%s.tar.gz"}\n' "$stem" >"$dest/$stem.json"
  done
  (cd "$dest" && sha256sum -- *.tar.gz >SHA256SUMS)
}

case $1 in
  api)
    case $2 in
      repos/ckm-php/ckm-dev/commits/main) printf '%s\n' "$FAKE_HEAD" ;;
      repos/ckm-php/ckm-dev/immutable-releases) printf 'true\n' ;;
      repos/ckm-php/ckm-dev/environments/release)
        # The real shape after D27: no required reviewers, so publishing
        # runs without a UI pause. The caller's --jq runs against it, so
        # the conductor's own query is what gets exercised.
        env_json=${GH_ENV_JSON:-'{"name":"release","protection_rules":[{"type":"branch_policy"}]}'}
        filter=''
        i=3
        while [ "$i" -le $# ]; do
          if [ "${!i}" = --jq ]; then
            j=$((i + 1))
            filter=${!j}
          fi
          i=$((i + 1))
        done
        if [ -n "$filter" ]; then
          jq -r "$filter" <<<"$env_json"
        else
          printf '%s\n' "$env_json"
        fi
        ;;
      repos/ckm-php/ckm-dev/actions/runs/*) printf '1\n' ;;
      repos/ckm-php/ckm-dev/git/ref/tags/*) log "api $2"; printf '{}\n' ;;
      *) printf 'stub gh: unhandled api: %s\n' "$2" >&2; exit 1 ;;
    esac
    ;;
  variable)
    # variable get RELEASE_GATE -e release -R <repo>
    printf 'armed\n'
    ;;
  workflow)
    # workflow run <wf> -R <repo> [args...]
    wf=$3
    n=$(cat "$GH_COUNT_DIR/$wf" 2>/dev/null || printf '0')
    printf '%s\n' "$((n + 1))" >"$GH_COUNT_DIR/$wf"
    log "workflow run $wf ${*:4}"
    ;;
  run)
    case $2 in
      list)
        wf='' event=''
        i=3
        while [ "$i" -le $# ]; do
          if [ "${!i}" = --workflow ]; then
            j=$((i + 1)); wf=${!j}
          elif [ "${!i}" = --event ]; then
            j=$((i + 1)); event=${!j}
          fi
          i=$((i + 1))
        done
        if [ "$event" = workflow_dispatch ]; then
          n=$(cat "$GH_COUNT_DIR/$wf" 2>/dev/null || printf '0')
          base=0
          case $wf in
            php-build.yml) base=100 ;;
            php-publish.yml) base=200 ;;
            nginx-build.yml) base=300 ;;
            nginx-publish.yml) base=400 ;;
            mysql-build.yml) base=600 ;;
            mysql-publish.yml) base=700 ;;
            catalog-check.yml) base=500 ;;
          esac
          # The real gh applies the caller's --jq; this call resolves to the
          # bare run id, or nothing when the workflow has not been dispatched.
          if [ "$n" -eq 0 ]; then
            printf '\n'
          else
            printf '%s\n' "$((base + n))"
          fi
        else
          printf '[{"databaseId": 1, "headSha": "%s", "status": "completed", "conclusion": "success"}]\n' \
            "$FAKE_HEAD"
        fi
        ;;
      view)
        # run view <id> -R <repo> --json status,conclusion,headSha --jq ...
        if [ -n "${GH_FAILING_RUNS:-}" ]; then
          case ",$GH_FAILING_RUNS," in
            *",$3,"*) printf 'completed\tfailure\t%s\n' "$FAKE_HEAD"; exit 0 ;;
          esac
        fi
        printf 'completed\tsuccess\t%s\n' "$FAKE_HEAD"
        ;;
      download)
        # run download <id> -R <repo> -n <artifact> -D <dir>
        id=$3 artifact='' dest=''
        i=4
        while [ "$i" -le $# ]; do
          if [ "${!i}" = -n ]; then
            j=$((i + 1)); artifact=${!j}
          elif [ "${!i}" = -D ]; then
            j=$((i + 1)); dest=${!j}
          fi
          i=$((i + 1))
        done
        tag=''
        case $id in
          101) tag=$PHP_TAG ;;
          301) tag=$NGINX_TAG ;;
          601) tag=$MYSQL_TAG ;;
          *) printf 'stub gh: no candidate for run %s\n' "$id" >&2; exit 1 ;;
        esac
        log "run download $id -n $artifact"
        materialize "$dest/$tag" "$tag"
        ;;
      *) printf 'stub gh: unhandled run call: %s\n' "$2" >&2; exit 1 ;;
    esac
    ;;
  release)
    case $2 in
      view)
        # release view <tag> -R <repo> --json assets|isDraft --jq ...
        if [ "$3" = catalog-v1 ]; then
          printf 'catalog-v1.json\n'
        else
          printf 'false\n'
        fi
        ;;
      download)
        if [ "$3" = catalog-v1 ]; then
          cat "$GH_CATALOG"
        else
          dest=''
          i=4
          while [ "$i" -le $# ]; do
            if [ "${!i}" = -D ]; then
              j=$((i + 1)); dest=${!j}
            fi
            i=$((i + 1))
          done
          log "release download $3"
          materialize "$dest" "$3"
        fi
        ;;
      *) printf 'stub gh: unhandled release call: %s\n' "$2" >&2; exit 1 ;;
    esac
    ;;
  attestation)
    # attestation verify <file> --repo <repo> --signer-workflow <wf>
    file=$3
    signer=''
    i=4
    while [ "$i" -le $# ]; do
      if [ "${!i}" = --signer-workflow ]; then
        j=$((i + 1)); signer=${!j}
      fi
      i=$((i + 1))
    done
    log "attest ${file##*/} $signer"
    ;;
  *) printf 'stub gh: unhandled: %s\n' "$*" >&2; exit 1 ;;
esac
STUB

  cat >"$bin/git" <<'STUB'
#!/usr/bin/env bash
# Stubbed git for the release-conductor self-test.
set -u
case "$1 $2" in
  'status --porcelain') exit 0 ;;
  'rev-parse HEAD') printf '%s\n' "$FAKE_HEAD"; exit 0 ;;
  *) printf 'stub git: unhandled: %s\n' "$*" >&2; exit 1 ;;
esac
STUB

  # The conductor prepends $HOME/.cargo/bin before calling ck-release, so
  # the cargo stub lives in a sandboxed HOME where nothing else exists.
  mkdir -p "$work/home/.cargo/bin"
  cat >"$work/home/.cargo/bin/cargo" <<'STUB'
#!/usr/bin/env bash
# Stubbed cargo for the release-conductor self-test.
set -u
if [ "$1 $2" = 'build -q' ]; then
  exit 0
fi
printf 'stub cargo: unhandled: %s\n' "$*" >&2
exit 1
STUB

  chmod +x "$bin/gh" "$bin/git" "$work/home/.cargo/bin/cargo"
}

# The sandbox's own ck-release: writes a schema-1 payload from the release
# folders, and re-checks each artifact's hash.
write_ck_stub() {
  cat >"$repo/target/debug/ck-release" <<'STUB'
#!/usr/bin/env bash
# Stubbed ck-release for the release-conductor self-test.
set -euo pipefail
command=$1
shift
sub=$1
shift

case $command in
  payload)
    # build --releases DIR --sequence N --expires DATE --out FILE
    releases='' sequence='' expires='' out=''
    while [ $# -gt 0 ]; do
      case $1 in
        --releases) releases=$2; shift 2 ;;
        --sequence) sequence=$2; shift 2 ;;
        --expires) expires=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        *) printf 'stub ck-release: unhandled: %s\n' "$1" >&2; exit 1 ;;
      esac
    done
    runtimes='[]'
    for dir in "$releases"/*/; do
      tag=$(basename "$dir")
      name=${tag%%-*}
      version=${tag#*-}
      # One artifact per archive actually present: two for PHP and Nginx,
      # one for MySQL (D26: Linux only).
      artifacts='[]'
      for f in "$dir/$tag"-*-*.tar.gz; do
        platform=$(basename "$f")
        platform=${platform#"$tag"-}
        platform=${platform%.tar.gz}
        h=$(sha256sum <"$f" | cut -d' ' -f1)
        s=$(wc -c <"$f" | tr -d ' ')
        artifact=$(jq -n --arg os "${platform%-*}" --arg arch "${platform##*-}" \
          --arg tag "$tag" --arg h "$h" --argjson s "$s" \
          '{os: $os, arch: $arch,
            url: "https://github.com/ckm-php/ckm-dev/releases/download/\($tag)/\($tag)-\($os)-\($arch).tar.gz",
            sha256: $h, size: $s, format: "tar.gz"}')
        artifacts=$(jq -n --argjson a "$artifacts" --argjson add "$artifact" '$a + [$add]')
      done
      runtime=$(jq -n --arg name "$name" --arg version "$version" --argjson artifacts "$artifacts" \
        '{name: $name, version: $version, license: "Test-only", artifacts: $artifacts}')
      runtimes=$(jq -n --argjson runs "$runtimes" --argjson add "$runtime" '$runs + [$add]')
    done
    epoch=$(date -u -d "$expires" +%s)
    jq -n --argjson sequence "$sequence" --argjson expires "$epoch" \
      --argjson runtimes "$runtimes" \
      '{schema: 1, sequence: $sequence, expires: $expires, runtimes: $runtimes}' >"$out"
    ;;
  assets)
    # verify --payload FILE --releases DIR
    payload='' releases=''
    while [ $# -gt 0 ]; do
      case $1 in
        --payload) payload=$2; shift 2 ;;
        --releases) releases=$2; shift 2 ;;
        *) printf 'stub ck-release: unhandled: %s\n' "$1" >&2; exit 1 ;;
      esac
    done
    n=0
    while IFS=$'\t' read -r name version os arch sha; do
      file="$releases/$name-$version/$name-$version-$os-$arch.tar.gz"
      if [ ! -f "$file" ]; then
        printf 'stub ck-release: missing file: %s\n' "$file" >&2
        exit 1
      fi
      if [ "$(sha256sum <"$file" | cut -d' ' -f1)" != "$sha" ]; then
        printf 'stub ck-release: hash mismatch: %s\n' "$file" >&2
        exit 1
      fi
      n=$((n + 1))
    done < <(jq -r '.runtimes[] | . as $r | .artifacts[] |
      [$r.name, $r.version, .os, .arch, .sha256] | @tsv' "$payload")
    printf 'ok: %s artifacts match the release files\n' "$n"
    ;;
  *) printf 'stub ck-release: unhandled: %s\n' "$command" >&2; exit 1 ;;
esac
STUB
  chmod +x "$repo/target/debug/ck-release"
}

# The catalog as it is published today, as the signed envelope GitHub
# serves: a base64 payload inside an envelope, exactly like the real file.
write_published_catalog() {
  local payload b64
  payload=$(jq -n '{
    schema: 1,
    sequence: 2,
    expires: 1800000000,
    runtimes: [
      {name: "php", version: "8.5.13-ck1", license: "PHP-3.01",
       artifacts: [
         {os: "linux", arch: "x86_64",
          url: "https://github.com/ckm-php/ckm-dev/releases/download/php-8.5.13-ck1/php-8.5.13-ck1-linux-x86_64.tar.gz",
          sha256: "00", size: 18, format: "tar.gz"},
         {os: "macos", arch: "aarch64",
          url: "https://github.com/ckm-php/ckm-dev/releases/download/php-8.5.13-ck1/php-8.5.13-ck1-macos-aarch64.tar.gz",
          sha256: "01", size: 18, format: "tar.gz"}]},
      {name: "nginx", version: "1.30.8-ck1", license: "BSD-2-Clause",
       artifacts: [
         {os: "linux", arch: "x86_64",
          url: "https://github.com/ckm-php/ckm-dev/releases/download/nginx-1.30.8-ck1/nginx-1.30.8-ck1-linux-x86_64.tar.gz",
          sha256: "02", size: 20, format: "tar.gz"},
         {os: "macos", arch: "aarch64",
          url: "https://github.com/ckm-php/ckm-dev/releases/download/nginx-1.30.8-ck1/nginx-1.30.8-ck1-macos-aarch64.tar.gz",
          sha256: "03", size: 20, format: "tar.gz"}]}
    ]}')
  b64=$(printf '%s' "$payload" | jq -r -Rs @base64)
  jq -n --arg payload "$b64" \
    '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' >"$published"
}

reset() {
  rm -rf "$state" "$repo"
  mkdir -p "$state" "$repo/catalog" "$repo/target/debug"
  rm -f "$counts"/*
  : >"$log"
  write_ck_stub
  write_published_catalog
  # The committed baseline the conductor signs on top of.
  cp "$published" "$repo/catalog/catalog-v1.json"
  export GH_CATALOG="$published"
  export GH_FAILING_RUNS=''
}

payload_runtimes() { # sorted, comma-joined: name-version per runtime
  jq -r '[.runtimes[] | "\(.name)-\(.version)"] | sort | join(",")' "$repo/catalog/payload-v1.json"
}

# The owner's offline step: an envelope carrying exactly the prepared
# payload bytes (the real one is produced by ck-release sign).
sign_payload() {
  local b64
  b64=$(jq -r -Rs @base64 <"$repo/catalog/payload-v1.json")
  jq -n --arg payload "$b64" \
    '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' \
    >"$repo/catalog/catalog-v1.json"
  export GH_CATALOG="$repo/catalog/catalog-v1.json"
}

# Drives one component from a fresh state to the sign gate: with no UI
# approval (D27), one command covers every phase.
drive_to_sign_gate() { # <component>
  run_conductor auto "$1"
}

# ------------------------------------------------------------- scenarios

write_stubs
export PATH="$bin:$PATH"
export HOME="$work/home"
export CK_RELEASE_STATE_DIR="$state"
export CK_RELEASE_POLL_SECONDS=0

# An old-conductor state file archives itself and the release starts fresh
# (D27: no manual removal).
reset
jq -n '{version: 1, head: "old"}' >"$state/release-state.json"
run_conductor next
assert_contains "the old state archives with a note" "$OUT" 'archived the old state to'
if ls "$state"/release-state.json.bak-* >/dev/null 2>&1; then
  ok "the old state file was archived, not deleted"
else
  bad "the old state file was not archived"
fi
assert_state "a fresh v2 state took its place" '.version' '2'

# A fresh state needs a component.
reset
run_conductor next
assert_contains "fresh next hint" "$OUT" 'No state yet. Run: catalog/release.sh auto php|nginx|mysql'
must_refuse "a fresh auto names the component" 'start with: catalog/release.sh auto php|nginx|mysql' auto

# D27 flipped the reviewer check: publishing runs with no UI approval, and a
# lingering required reviewer would stall the publish job for its whole
# timeout, so one is refused with the way out.
reset
GH_ENV_JSON='{"name":"release","protection_rules":[{"type":"required_reviewers","reviewers":[{"type":"User","reviewer":{"login":"owner"}}]}]}' export GH_ENV_JSON
must_refuse "a lingering required reviewer refuses to publish" 'still requires approval' auto mysql
unset GH_ENV_JSON

# A PHP release: one command from the clean build dispatch to the sign gate
# (D27: no UI approval in between).
reset
must_pass "auto php runs the release to the sign gate" auto php
assert_contains "build gate message" "$OUT" "build gate: php build run 101 dispatched"
assert_state "build run recorded" '.clean_run_id' '101'
assert_log "php build dispatched with the clean scope" \
  "workflow run php-build.yml -R ckm-php/ckm-dev --ref main -f clean=true -f lines=8.5 -f oses=linux macos"
assert_contains "candidate verified" "$OUT" "clean php candidate ready: run 101 (tag $PHP_TAG)"
assert_log "candidate artifact downloaded after the build" "run download 101 -n release-set"
assert_log "publish dispatched with the candidate" \
  "workflow run php-publish.yml -R ckm-php/ckm-dev -f run_id=101 -f commit=$FAKE_HEAD"
assert_contains "release verified" "$OUT" "published release and tag: $PHP_TAG"
assert_state "component recorded" '.component' 'php'
assert_state "tag recorded" '.tag' "$PHP_TAG"
assert_log "existing php release fetched" "release download php-8.5.13-ck1"
assert_log "existing nginx release fetched" "release download nginx-1.30.8-ck1"
assert_log "new release fetched" "release download $PHP_TAG"
assert_log "php archives attest against php-publish" \
  "attest php-8.5.13-ck1-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/php-publish.yml"
assert_log "nginx archives attest against nginx-publish" \
  "attest nginx-1.30.8-ck1-macos-aarch64.tar.gz ckm-php/ckm-dev/.github/workflows/nginx-publish.yml"
assert_log "the new archive attests too" \
  "attest $PHP_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/php-publish.yml"
assert_contains "payload at the next sequence" "$OUT" "catalog payload ready: sequence 3"
assert_contains "sign block uses the previous envelope" "$OUT" \
  "--previous catalog/catalog-v1.json"
assert_contains "sign block replaces the asset" "$OUT" \
  "gh release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev --clobber"
assert_contains "sign block chains its steps" "$OUT" \
  "--out catalog/catalog-v1.json &&"
if [[ $OUT == *--first* ]]; then
  bad "no first-catalog signing left"
else
  ok "no first-catalog signing left"
fi
assert_state "phase at the sign gate" '.phase' 'catalog-prepared'
assert_state "target sequence recorded" '.target_sequence' '3'
assert_equals "payload sequence" "$(jq -r .sequence "$repo/catalog/payload-v1.json")" '3'
assert_equals "payload holds the whole set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,php-8.5.13-ck1,$PHP_TAG"

# The gate holds until the owner signs: the old envelope cannot pass.
must_refuse "an unsigned catalog cannot pass" 'does not carry the prepared payload' auto
assert_state "phase still at the sign gate" '.phase' 'catalog-prepared'
run_conductor next
assert_contains "next names the sign gate" "$OUT" 'Sign, verify and upload offline'

# Signed and uploaded: the catalog check runs and the commit hint appears.
sign_payload
must_pass "auto php finishes with the catalog check" auto
assert_log "catalog check dispatched in run mode" \
  "workflow run catalog-check.yml -R ckm-php/ckm-dev -f mode=run"
assert_contains "green banner" "$OUT" "CATALOG CHECK GREEN."
assert_contains "commit hint names the release and only the two files" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (php 8.5.14-ck1)\" -- catalog/payload-v1.json catalog/catalog-v1.json"
assert_state "phase complete" '.phase' 'catalog-checked'
run_conductor next
assert_contains "done hint" "$OUT" 'Commit/push the two catalog JSON files'

# A failed catalog check keeps the gate closed, and a retry reuses the run.
reset
drive_to_sign_gate php
GH_FAILING_RUNS=501
export GH_FAILING_RUNS
sign_payload
must_refuse "a failed catalog check keeps the gate closed" 'ended with failure' auto
assert_state "phase held at the sign gate" '.phase' 'catalog-prepared'
GH_FAILING_RUNS=''
export GH_FAILING_RUNS
must_pass "the gate opens once the check is green" auto
assert_contains "green banner after the retry" "$OUT" "CATALOG CHECK GREEN."

# After the data-only push, the next release archives the completed state
# itself and starts fresh (D27: no manual removal).
FAKE_HEAD=$OTHER_HEAD
export FAKE_HEAD
run_conductor next
assert_contains "next points at the next release" "$OUT" 'The previous release is complete and pushed'
assert_contains "next names the automatic archive" "$OUT" 'archives its state automatically'
must_pass "auto after the finished release archives and starts the next" auto nginx
assert_contains "the archive is noted" "$OUT" 'archived the old state to'
assert_state "the new release is recorded" '.component' 'nginx'
assert_state "the new release reached the sign gate" '.phase' 'catalog-prepared'
FAKE_HEAD=1111111111111111111111111111111111111111
export FAKE_HEAD

# A Nginx release: no PHP scope, its own artifact name and signer, one
# command to the sign gate.
reset
must_pass "auto nginx runs the release to the sign gate" auto nginx
nginx_line=$(grep '^workflow run nginx-build' "$log" || true)
assert_equals "nginx build dispatched without a php scope" "$nginx_line" \
  "workflow run nginx-build.yml -R ckm-php/ckm-dev --ref main"
assert_log "nginx candidate by run attempt" "run download 301 -n nginx-release-set-1"
assert_state "nginx tag recorded" '.tag' "$NGINX_TAG"
assert_log "nginx publish dispatched" \
  "workflow run nginx-publish.yml -R ckm-php/ckm-dev -f run_id=301 -f commit=$FAKE_HEAD"
assert_contains "nginx payload at the next sequence" "$OUT" "catalog payload ready: sequence 3"
assert_log "the new nginx release is fetched" "release download $NGINX_TAG"
assert_log "the new nginx archive attests against nginx-publish" \
  "attest $NGINX_TAG-macos-aarch64.tar.gz ckm-php/ckm-dev/.github/workflows/nginx-publish.yml"
assert_equals "nginx payload holds the whole set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1"
must_refuse "an unsigned nginx catalog cannot pass" 'does not carry the prepared payload' auto nginx
sign_payload
must_pass "auto nginx finishes with the catalog check" auto nginx
assert_contains "nginx commit hint" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (nginx 1.31.0-ck1)\""

# A MySQL release: Linux only (D26), one archive, its own signer, one
# command to the sign gate.
reset
must_pass "auto mysql runs the release to the sign gate" auto mysql
mysql_line=$(grep '^workflow run mysql-build' "$log" || true)
assert_equals "mysql build dispatched without a php scope" "$mysql_line" \
  "workflow run mysql-build.yml -R ckm-php/ckm-dev --ref main"
assert_log "mysql candidate by run attempt" "run download 601 -n mysql-release-set-1"
assert_state "mysql tag recorded" '.tag' "$MYSQL_TAG"
assert_log "mysql publish dispatched" \
  "workflow run mysql-publish.yml -R ckm-php/ckm-dev -f run_id=601 -f commit=$FAKE_HEAD"
assert_contains "mysql payload at the next sequence" "$OUT" "catalog payload ready: sequence 3"
assert_log "the new mysql release is fetched" "release download $MYSQL_TAG"
assert_log "the new mysql archive attests against mysql-publish" \
  "attest $MYSQL_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/mysql-publish.yml"
assert_equals "mysql payload holds the whole set" "$(payload_runtimes)" \
  "$MYSQL_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"
assert_equals "five archives attest in the mysql set" "$(grep -c '^attest ' "$log")" '5'
must_refuse "an unsigned mysql catalog cannot pass" 'does not carry the prepared payload' auto mysql
sign_payload
must_pass "auto mysql finishes with the catalog check" auto mysql
assert_contains "mysql commit hint" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (mysql 8.4.13.1-ck1)\""

# A re-sign: no build, no publish, the same runtime set at the next sequence.
reset
must_pass "re-sign prepares the payload" re-sign
assert_log_absent "no workflow is dispatched" "workflow run "
assert_log "the listed php release is fetched" "release download php-8.5.13-ck1"
assert_log "the listed nginx release is fetched" "release download nginx-1.30.8-ck1"
assert_contains "re-sign payload at the next sequence" "$OUT" "catalog payload ready: sequence 3"
assert_equals "re-sign keeps the runtime set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,php-8.5.13-ck1"
must_refuse "an unsigned re-sign cannot pass" 'does not carry the prepared payload' auto
sign_payload
must_pass "re-sign finishes with the catalog check" auto
assert_contains "re-sign commit hint" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (re-sign)\""

# A changed main head makes the state stale mid-flight.
reset
run_conductor auto php
FAKE_HEAD=$OTHER_HEAD
export FAKE_HEAD
must_refuse "a changed head refuses to continue" 'main head changed' auto
FAKE_HEAD=1111111111111111111111111111111111111111
export FAKE_HEAD

# A different component cannot hijack the in-flight release.
must_refuse "auto refuses a different component" 'an in-flight php release is recorded' auto nginx
must_refuse "prepare refuses a different component" 'an in-flight php release is recorded' prepare nginx

if [[ $fail_count != 0 ]]; then
  printf 'release-selftest: %s check(s) failed\n' "$fail_count" >&2
  exit 1
fi
printf 'release-selftest: %s checks passed\n' "$ok_count"
