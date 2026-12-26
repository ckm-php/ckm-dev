#!/usr/bin/env bash
# The release command's self-test. It copies release.sh into a sandbox
# checkout and drives it against a fake GitHub (gh), git, cargo and
# ck-release: no network, no dispatch, no key and no real repository. The
# command `cd`s to its own folder, so only the sandbox copy ever runs.
#
# The fake gh keeps runs and releases in files, takes the run title from the
# dispatched `request`, and logs every call, so the test asserts both the
# flow (what was dispatched, with which arguments) and the refusals.
set -euo pipefail

TESTS_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO_ROOT=$(cd "$TESTS_DIR/../.." && pwd -P)

work=$(mktemp -d "${TMPDIR:-/tmp}/ck-release-selftest.XXXXXXXX")
SIGNER_PID=''
cleanup() {
  if [[ -n $SIGNER_PID ]]; then
    kill "$SIGNER_PID" 2>/dev/null || true
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT

bin="$work/bin"
repo="$work/repo"
state="$work/state"
FAKE="$work/github"

HEAD_A=1111111111111111111111111111111111111111
HEAD_B=2222222222222222222222222222222222222222
OLD_COMMIT=0000000000000000000000000000000000000001
PHP_TAG='php-8.5.14-ck1'
PHP84_TAG='php-8.4.29-ck1'
NGINX_TAG='nginx-1.31.0-ck1'
MYSQL_TAG='mysql-8.4.14.1-ck1'
VALKEY_TAG='valkey-9.2.3-ck1'
MAILPIT_TAG='mailpit-1.35.2-ck1'
COMPOSER_TAG='composer-2.11.5-ck1'
PHPMYADMIN_TAG='phpmyadmin-5.2.4-ck1'
HEAD_C=3333333333333333333333333333333333333333
FAKE_APP_VERSION='0.3.0'
APP_DEB="ck-dev_${FAKE_APP_VERSION}_amd64.deb"
FAKE_REPO=$repo
export FAKE FAKE_REPO PHP_TAG NGINX_TAG MYSQL_TAG VALKEY_TAG MAILPIT_TAG COMPOSER_TAG PHPMYADMIN_TAG FAKE_APP_VERSION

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

check() { # <label> <command...>: passes when the command succeeds
  local label=$1
  shift
  if "$@"; then
    ok "$label"
  else
    bad "$label"
  fi
}

assert_contains() { # <label> <haystack> <needle>
  if [[ $2 == *"$3"* ]]; then
    ok "$1"
  else
    bad "$1 (missing: $3)
--- output ---
$2"
  fi
}

assert_absent() { # <label> <haystack> <needle>
  if [[ $2 == *"$3"* ]]; then
    bad "$1 (unexpected: $3)"
  else
    ok "$1"
  fi
}

assert_equals() { # <label> <actual> <expected>
  if [[ $2 == "$3" ]]; then
    ok "$1"
  else
    bad "$1 (got: $2, want: $3)"
  fi
}

gh_log() { cat "$FAKE/gh.log"; }
exists_glob() { compgen -G "$1" >/dev/null; }
ck_log() { cat "$FAKE/ck.log"; }

log_count() { # <fixed string> -> lines of the gh log holding it
  grep -cF -- "$1" "$FAKE/gh.log" || true
}

jstate() { # <job> <jq filter>
  jq -r "$2" "$state/jobs/$1.json"
}

run_release() { # sets OUT and STATUS
  OUT=$(bash "$repo/release.sh" "$@" 2>&1) && STATUS=0 || STATUS=$?
}

must_pass() { # <label> <args...>
  local label=$1
  shift
  run_release "$@"
  if [[ $STATUS == 0 ]]; then
    ok "$label"
  else
    bad "$label (exit $STATUS)
$OUT"
  fi
}

must_refuse() { # <label> <needle> <args...>
  local label=$1 needle=$2
  shift 2
  run_release "$@"
  if [[ $STATUS != 0 && $OUT == *"$needle"* ]]; then
    ok "$label"
  else
    bad "$label (exit $STATUS, wanted a refusal naming: $needle)
$OUT"
  fi
}

# --------------------------------------------------------------- the fakes

write_stubs() {
  mkdir -p "$bin" "$work/home/.cargo/bin"

  cat >"$bin/gh" <<'STUB'
#!/usr/bin/env bash
# Fake gh: answers only the calls release.sh makes, with GitHub's JSON shapes.
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE/gh.log.raw"
log() { printf '%s\n' "$*" >>"$FAKE/gh.log"; }
fail() { printf 'fake gh: %s\n' "$*" >&2; exit 1; }
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
in_list() { [[ " ${2:-} " == *" $1 "* ]]; }

opt() { # <flag> <args...> -> the value after <flag>
  local flag=$1
  shift
  while (($#)); do
    if [[ $1 == "$flag" ]]; then
      printf '%s\n' "${2:-}"
      return 0
    fi
    shift
  done
  return 1
}

fval() { # <key> <args...> -> the value of `-f key=value`
  local key=$1
  shift
  while (($#)); do
    if [[ $1 == -f && ${2:-} == "$key="* ]]; then
      printf '%s\n' "${2#"$key="}"
      return 0
    fi
    shift
  done
  return 1
}

next_id() {
  local n
  n=$(cat "$FAKE/counter")
  n=$((n + 1))
  printf '%s\n' "$n" >"$FAKE/counter"
  printf '%s\n' "$n"
}

update() { # <file> <jq filter> [jq args...]
  local file=$1 filter=$2 tmp
  shift 2
  tmp=$(mktemp "$FAKE/.tmp.XXXXXX")
  jq "$@" "$filter" "$file" >"$tmp"
  mv "$tmp" "$file"
}

title_of() {
  case $1 in
    php-build.yml) echo 'PHP build' ;;
    php-publish.yml) echo 'PHP publish' ;;
    nginx-build.yml) echo 'Nginx build' ;;
    nginx-publish.yml) echo 'Nginx publish' ;;
    mysql-build.yml) echo 'MySQL build' ;;
    mysql-publish.yml) echo 'MySQL publish' ;;
    valkey-build.yml) echo 'Valkey build' ;;
    valkey-publish.yml) echo 'Valkey publish' ;;
    repack-build.yml) echo 'Repack build' ;;
    repack-publish.yml) echo 'Repack publish' ;;
    catalog-check.yml) echo 'Catalog check' ;;
    desktop-build.yml) echo 'Desktop build' ;;
    *) fail "unknown workflow $1" ;;
  esac
}

# The release title release-drafts.sh gives a tag's runtime.
release_title() { # <tag>
  case ${1%%-*} in
    php) echo PHP ;;
    nginx) echo Nginx ;;
    mysql) echo MySQL ;;
    valkey) echo Valkey ;;
    mailpit) echo Mailpit ;;
    composer) echo Composer ;;
    phpmyadmin) echo phpMyAdmin ;;
    *) fail "no release title for $1" ;;
  esac
}

php_version() { # <line>
  local pair
  for pair in $FAKE_PHP_VERSIONS; do
    if [[ ${pair%%=*} == "$1" ]]; then
      printf '%s\n' "${pair#*=}"
      return 0
    fi
  done
  fail "no PHP version for line $1"
}

# The platforms a tag's release holds: $FAKE/platforms/<tag> when the test
# wrote one (the old two-archive tags), else Linux for the Linux-only
# runtimes, else the new builds' set. Kept in step with tag_platforms in the
# test.
tag_platforms() { # <tag>
  if [[ -f $FAKE/platforms/$1 ]]; then
    cat "$FAKE/platforms/$1"
  elif [[ $1 =~ ^(mysql|valkey|mailpit|composer|phpmyadmin)- ]]; then
    echo linux-x86_64
  else
    echo "${FAKE_NEW_PLATFORMS:-linux-x86_64}"
  fi
}

# One release folder with the tag's platforms. The bytes depend only on the
# tag and platform, so a candidate and its published release are the same
# files.
materialize() { # <dest> <tag> [archives]
  local dest=$1 tag=$2 only=${3:-} platforms p stem
  platforms=$(tag_platforms "$tag")
  mkdir -p "$dest"
  for p in $platforms; do
    stem="$tag-$p"
    printf 'fake archive %s %s\n' "$tag" "$p" >"$dest/$stem.tar.gz"
    if [[ -z $only ]]; then
      printf '{"file":"%s.tar.gz"}\n' "$stem" >"$dest/$stem.json"
    fi
  done
  # A tag the test empties holds no archive, only an empty SHA256SUMS.
  if [[ -z $only && -z $platforms ]]; then
    : >"$dest/SHA256SUMS"
  elif [[ -z $only ]]; then
    (cd "$dest" && sha256sum -- *.tar.gz >SHA256SUMS)
  fi
}

run_record() { # <id> -> the run's JSON, or nothing
  jq -c --argjson id "$1" 'first(.[] | select(.databaseId == $id)) // empty' "$FAKE/runs.json"
}

add_run() { # <workflow> <title> <tag> <build run> [release] -> the new id
  local id
  id=$(next_id)
  update "$FAKE/runs.json" '. + [{databaseId: $id, workflow: $wf, displayTitle: $title,
      headSha: $head, createdAt: $created, tag: $tag, buildRun: $build, release: $release,
      views: 0, status: "queued", conclusion: ""}]' \
    --argjson id "$id" --arg wf "$1" --arg title "$2" --arg head "$FAKE_HEAD" \
    --arg created "${FAKE_CREATED_AT:-$(now)}" --arg tag "$3" --arg build "$4" --arg release "${5:-}"
  printf '%s\n' "$id"
}

deb_bytes() { # the deb the build makes, the same in the artifact and the draft
  printf 'fake deb %s\n' "$FAKE_APP_VERSION"
}

# The desktop run's three jobs, by the workflow's job names. Each knob
# overrides one job's conclusion; the draft job runs only in release mode.
desktop_jobs_json() { # <run json> <status>
  local run=$1 status=$2 deb install draft
  if [[ $(jq -r .workflow <<<"$run") != desktop-build.yml ]]; then
    printf '[]\n'
    return 0
  fi
  if [[ $status != completed ]]; then
    printf '[]\n'
    return 0
  fi
  deb=${FAKE_DESKTOP_DEB:-success}
  install=${FAKE_DESKTOP_INSTALL:-success}
  draft=skipped
  if [[ $(jq -r .release <<<"$run") == true ]]; then
    draft=success
  fi
  draft=${FAKE_DESKTOP_DRAFT_JOB:-$draft}
  jq -n --arg deb "$deb" --arg install "$install" --arg draft "$draft" '[
    {name: "Linux deb (ubuntu-24.04)", conclusion: $deb},
    {name: "Install test (ubuntu:24.04 container and runner)", conclusion: $install},
    {name: "Draft release", conclusion: $draft}]'
}

add_asset() { # <name> <content file> [digest] -> the asset's JSON
  local id digest
  id=$(next_id)
  cp "$2" "$FAKE/assets/$id"
  digest=${3:-sha256:$(sha256sum <"$2" | cut -d' ' -f1)}
  jq -nc --argjson id "$id" --arg name "$1" --arg digest "$digest" \
    '{id: $id, name: $name, state: "uploaded", digest: $digest}'
}

# What release-draft.sh leaves: one draft carrying the run's marker, with the
# deb and SHA256SUMS. Each knob breaks one thing the command must check.
desktop_outcome() { # <run json>
  local run=$1 id run_id head version deb dir assets sums_hash decoy
  run_id=$(jq -r .databaseId <<<"$run")
  head=$(jq -r .headSha <<<"$run")
  version=$FAKE_APP_VERSION
  deb="ck-dev_${version}_amd64.deb"
  dir=$(mktemp -d "$FAKE/.draft.XXXXXX")
  deb_bytes >"$dir/$deb"
  if [[ ${FAKE_DRAFT_OTHER_DEB:-} == 1 ]]; then
    printf 'another deb\n' >"$dir/$deb"
  fi
  sums_hash=$(sha256sum <"$dir/$deb" | cut -d' ' -f1)
  if [[ ${FAKE_DRAFT_BAD_SUMS:-} == 1 ]]; then
    sums_hash=0000000000000000000000000000000000000000000000000000000000000000
  fi
  printf '%s  %s\n' "$sums_hash" "$deb" >"$dir/SHA256SUMS"
  assets=$(jq -nc --argjson a "$(add_asset "$deb" "$dir/$deb")" --argjson b "$(add_asset SHA256SUMS "$dir/SHA256SUMS")" '[$a, $b]')
  if [[ ${FAKE_DRAFT_EXTRA_ASSET:-} == 1 ]]; then
    printf 'extra\n' >"$dir/extra.txt"
    assets=$(jq -c --argjson c "$(add_asset extra.txt "$dir/extra.txt")" '. + [$c]' <<<"$assets")
  fi
  if [[ ${FAKE_DRAFT_DECOY:-} == 1 ]]; then
    # Another run's leftover draft of the same tag: only the marker tells.
    decoy=$(next_id)
    update "$FAKE/releases.json" '. + [{id: $id, tag_name: $tag, name: $name, draft: true,
        target_commitish: $head, body: "<!-- ck-dev-app-release:7/1:\($tag) -->\n",
        html_url: "https://github.com/ckm-php/ckm-dev/releases/tag/untagged-decoy", assets: []}]' \
      --argjson id "$decoy" --arg tag "v$version" --arg name "CK Dev $version" --arg head "$head"
  fi
  id=$(next_id)
  update "$FAKE/releases.json" '. + [{id: $id, tag_name: $tag, name: $name,
      draft: ($published | not), target_commitish: $head,
      body: "CK Dev \($version) for Linux.\n\n<!-- ck-dev-app-release:\($run)/1:\($tag) -->\n",
      html_url: "https://github.com/ckm-php/ckm-dev/releases/tag/untagged-0123abcd", assets: $assets}]' \
    --argjson id "$id" --arg tag "v$version" --arg name "CK Dev $version" --arg head "$head" \
    --arg version "$version" --arg run "$run_id" --argjson assets "$assets" \
    --argjson published "$([[ ${FAKE_DRAFT_NOT_DRAFT:-} == 1 ]] && echo true || echo false)"
  rm -rf "$dir"
}

# A finished publish run leaves what the real workflow would: a published
# release with its tag at the run's commit, attested by that run's workflow,
# or (on failure, when asked) a leftover draft with a temporary tag.
publish_outcome() { # <run json> <conclusion>
  local run=$1 conclusion=$2 tag title version id
  tag=$(jq -r .tag <<<"$run")
  title=$(release_title "$tag")
  version=${tag#*-}
  if [[ $conclusion == success ]]; then
    id=$(next_id)
    update "$FAKE/releases.json" '. + [{id: $id, tag_name: $tag, name: $name, draft: false}]' \
      --argjson id "$id" --arg tag "$tag" --arg name "$title $version"
    jq -r .headSha <<<"$run" >"$FAKE/tags/$tag"
    jq -r .workflow <<<"$run" >"$FAKE/signers/$tag"
    if [[ -n ${FAKE_SWITCH_ON_PUBLISH:-} ]]; then
      # The owner edits the switch while the publish runs.
      printf '{"schema":1,"active":%s}\n' "$FAKE_SWITCH_ON_PUBLISH" >"$FAKE_REPO/catalog/platforms.json"
    fi
  elif [[ ${FAKE_PUBLISH_DRAFT:-} == 1 ]]; then
    id=$(next_id)
    update "$FAKE/releases.json" '. + [{id: $id, tag_name: "untagged-0123abcd", name: $name, draft: true}]' \
      --argjson id "$id" --arg name "$title $version"
  fi
}

path=''
for a in "$@"; do
  if [[ $a == repos/* ]]; then
    path=$a
    break
  fi
done

case $1 in
  api)
    case $path in
      repos/ckm-php/ckm-dev/commits/main) printf '{"sha":"%s"}\n' "$FAKE_HEAD" ;;
      repos/ckm-php/ckm-dev/immutable-releases) printf '{"enabled":true}\n' ;;
      repos/ckm-php/ckm-dev/environments/release)
        default_env='{"name":"release","protection_rules":[{"type":"branch_policy"}]}'
        printf '%s\n' "${GH_ENV_JSON:-$default_env}"
        ;;
      'repos/ckm-php/ckm-dev/releases?per_page=100') cat "$FAKE/releases.json" ;;
      repos/ckm-php/ckm-dev/releases/tags/catalog-v1)
        log 'api release catalog-v1'
        if [[ -f $FAKE/served.json ]]; then
          printf '{"tag_name":"catalog-v1","assets":[{"id":9,"name":"catalog-v1.json","state":"uploaded"}]}\n'
        elif [[ -e $FAKE/starter ]]; then
          printf '{"tag_name":"catalog-v1","assets":[{"id":9,"name":"catalog-v1.json","state":"starter"}]}\n'
        else
          printf '{"tag_name":"catalog-v1","assets":[]}\n'
        fi
        ;;
      repos/ckm-php/ckm-dev/git/matching-refs/tags/*)
        tag=${path##*/}
        if [[ -f $FAKE/tags/$tag ]]; then
          printf '[{"ref":"refs/tags/%s"}]\n' "$tag"
        else
          printf '[]\n'
        fi
        ;;
      repos/ckm-php/ckm-dev/releases/assets/*)
        id=${path##*/}
        [[ " $* " == *' -H Accept: application/octet-stream '* ]] || fail "asset $id asked without the octet-stream Accept header"
        [[ -f $FAKE/assets/$id ]] || fail "HTTP 404: no asset $id"
        log "api asset $id"
        cat "$FAKE/assets/$id"
        ;;
      repos/ckm-php/ckm-dev/git/ref/tags/*)
        tag=${path##*/}
        [[ -f $FAKE/tags/$tag ]] || fail "HTTP 404: no tag $tag"
        printf '{"object":{"type":"commit","sha":"%s"}}\n' "$(cat "$FAKE/tags/$tag")"
        ;;
      *) fail "unhandled api: $*" ;;
    esac
    ;;
  variable)
    printf 'armed\n'
    ;;
  workflow)
    wf=$3
    request=$(fval request "$@" || true)
    log "workflow run $wf ${*:4}"
    if [[ ${FAKE_DISPATCH_FAIL:-} == "$wf" ]]; then
      fail "HTTP 500: dispatch failed"
    fi
    tag='' build=''
    case $wf in
      php-build.yml) tag="php-$(php_version "$(fval lines "$@")")" ;;
      nginx-build.yml) tag=$NGINX_TAG ;;
      mysql-build.yml) tag=$MYSQL_TAG ;;
      valkey-build.yml) tag=$VALKEY_TAG ;;
      repack-build.yml)
        name=$(fval name "$@") || fail 'repack-build.yml dispatched without a name'
        case $name in
          mailpit) tag=$MAILPIT_TAG ;;
          composer) tag=$COMPOSER_TAG ;;
          phpmyadmin) tag=$PHPMYADMIN_TAG ;;
          *) fail "repack-build.yml has no name $name" ;;
        esac
        ;;
      desktop-build.yml) tag="v$FAKE_APP_VERSION" ;;
      *-publish.yml)
        build=$(fval run_id "$@")
        tag=$(run_record "$build" | jq -r .tag)
        if [[ $wf == repack-publish.yml ]]; then
          name=$(fval name "$@") || fail 'repack-publish.yml dispatched without a name'
          [[ $name == "${tag%%-*}" ]] || fail "repack-publish.yml dispatched for $name, but build run $build made $tag"
        elif fval name "$@" >/dev/null; then
          fail "$wf takes no name"
        fi
        ;;
    esac
    if [[ $wf == repack-* ]]; then
      title="$(title_of "$wf") $(fval name "$@") $request"
    else
      title="$(title_of "$wf") $request"
    fi
    if [[ ${FAKE_DISPATCH_AT:-} == "$wf="* ]]; then
      # main moved between the head check and the dispatch
      FAKE_HEAD=${FAKE_DISPATCH_AT#*=}
    fi
    id=$(add_run "$wf" "$title" "$tag" "$build" "$(fval release "$@" || true)")
    if [[ ${FAKE_DUP_DISPATCH:-} == "$wf" ]]; then
      add_run "$wf" "$title" "$tag" "$build" >/dev/null
    fi
    if [[ ${FAKE_STRANGER_DISPATCH:-} == "$wf" ]]; then
      add_run "$wf" "$(title_of "$wf") req-ffffffffffffffff" "$tag" "$build" >/dev/null
    fi
    if [[ ${FAKE_WORKFLOW_NOISE:-} == 1 ]]; then
      printf 'Created workflow_dispatch event for %s at main\n' "$wf"
      printf 'https://github.com/ckm-php/ckm-dev/actions/runs/%s\n' "$id"
    fi
    if [[ ${FAKE_KILL_AFTER_DISPATCH:-} == "$wf" ]]; then
      kill -KILL "$PPID"
    fi
    ;;
  run)
    case $2 in
      list)
        wf=$(opt --workflow "$@")
        if [[ $wf == ci.yml ]]; then
          printf '[{"databaseId":9000,"headSha":"%s","createdAt":"%s"}]\n' "$FAKE_HEAD" "$(now)"
        else
          jq --arg wf "$wf" '[.[] | select(.workflow == $wf)
            | {databaseId, displayTitle, headSha, createdAt}] | reverse' "$FAKE/runs.json"
        fi
        ;;
      view)
        id=$3
        if [[ $id == 9000 ]]; then
          printf '{"status":"completed","conclusion":"success","headSha":"%s"}\n' "$FAKE_HEAD"
          exit 0
        fi
        run=$(run_record "$id")
        [[ -n $run ]] || fail "no run $id"
        wf=$(jq -r .workflow <<<"$run")
        status=$(jq -r .status <<<"$run")
        conclusion=$(jq -r .conclusion <<<"$run")
        if [[ $status != completed ]]; then
          views=$(($(jq -r .views <<<"$run") + 1))
          # The first look finds every run in progress, with an empty
          # conclusion, as a run that has just started.
          if ((views >= 2)) && ! in_list "$wf" "${FAKE_PENDING_WORKFLOWS:-}"; then
            status=completed conclusion=success
            if in_list "$wf" "${FAKE_FAIL_WORKFLOWS:-}"; then
              conclusion=failure
            fi
            if [[ $wf == *-publish.yml ]]; then
              publish_outcome "$run" "$conclusion"
            fi
            if [[ $wf == desktop-build.yml && $conclusion == success && $(jq -r .release <<<"$run") == true &&
              ${FAKE_DESKTOP_DRAFT_JOB:-success} == success ]]; then
              desktop_outcome "$run"
            fi
          else
            status=in_progress conclusion=''
          fi
          update "$FAKE/runs.json" 'map(if .databaseId == $id
              then .views = $views | .status = $status | .conclusion = $conclusion else . end)' \
            --argjson id "$id" --argjson views "$views" --arg status "$status" --arg conclusion "$conclusion"
        fi
        jq -n --arg status "$status" --arg conclusion "$conclusion" \
          --arg sha "${FAKE_VIEW_SHA:-$(jq -r .headSha <<<"$run")}" \
          --arg created "$(jq -r .createdAt <<<"$run")" \
          --argjson jobs "$(desktop_jobs_json "$run" "$status")" \
          '{status: $status, conclusion: $conclusion, headSha: $sha, createdAt: $created, attempt: 1, jobs: $jobs}'
        ;;
      download)
        id=$3
        artifact=$(opt -n "$@")
        dest=$(opt -D "$@")
        run=$(run_record "$id")
        [[ -n $run ]] || fail "no run $id"
        case $(jq -r .workflow <<<"$run") in
          php-build.yml) want='release-set' ;;
          nginx-build.yml) want='nginx-release-set-1' ;;
          mysql-build.yml) want='mysql-release-set-1' ;;
          valkey-build.yml) want='valkey-release-set-1' ;;
          repack-build.yml) want="$(jq -r '.tag | split("-")[0]' <<<"$run")-release-set-1" ;;
          desktop-build.yml) want='ck-dev-linux-deb' ;;
          *) fail "run $id has no release set" ;;
        esac
        [[ $artifact == "$want" ]] || fail "no artifact $artifact in run $id"
        log "run download $id -n $artifact"
        if [[ $want == ck-dev-linux-deb ]]; then
          mkdir -p "$dest"
          deb_bytes >"$dest/ck-dev_${FAKE_APP_VERSION}_amd64.deb"
          if [[ ${FAKE_ARTIFACT_EXTRA:-} == 1 ]]; then
            printf 'stray\n' >"$dest/stray.txt"
          fi
          exit 0
        fi
        materialize "$dest/$(jq -r .tag <<<"$run")" "$(jq -r .tag <<<"$run")"
        if [[ ${FAKE_EXTRA_FOLDER:-} == 1 ]]; then
          materialize "$dest/php-8.3.99-ck1" php-8.3.99-ck1
        fi
        ;;
      *) fail "unhandled run call: $*" ;;
    esac
    ;;
  release)
    case $2 in
      download)
        tag=$3
        if [[ $tag == catalog-v1 ]]; then
          [[ -f $FAKE/served.json ]] || fail 'no assets match the file pattern'
          cp "$FAKE/served.json" "$(opt -O "$@")"
          exit 0
        fi
        published=$(jq --arg tag "$tag" 'any(.[]; .tag_name == $tag and (.draft | not))' "$FAKE/releases.json")
        [[ $published == true ]] || fail "release not found: $tag"
        log "release download $tag"
        if pattern=$(opt -p "$@"); then
          [[ $pattern == '*.tar.gz' ]] || fail "unexpected pattern $pattern"
          materialize "$(opt -D "$@")" "$tag" archives
        else
          materialize "$(opt -D "$@")" "$tag"
        fi
        ;;
      upload)
        [[ $3 == catalog-v1 ]] || fail "unexpected upload to $3"
        log "release upload $3"
        # --clobber deletes the old asset before it uploads, and a 502 can
        # leave an empty asset in state "starter" (GitHub's REST docs), so a
        # failed upload leaves the release with no catalog to download.
        rm -f -- "$FAKE/served.json" "$FAKE/starter"
        if [[ ${FAKE_UPLOAD_FAIL_ONCE:-} == 1 && ! -e $FAKE/upload-failed ]]; then
          : >"$FAKE/upload-failed"
          : >"$FAKE/starter"
          fail 'HTTP 502: upload failed'
        fi
        cp "$4" "$FAKE/served.json"
        ;;
      *) fail "unhandled release call: $*" ;;
    esac
    ;;
  attestation)
    file=$3
    log "attest ${file##*/} $(opt --signer-workflow "$@") $(opt --source-ref "$@")"
    if [[ $(opt --source-ref "$@") != refs/heads/main ]]; then
      fail 'attestation verify without --source-ref refs/heads/main'
    fi
    if [[ ${FAKE_ATTEST_FAIL:-} == 1 ]]; then
      fail 'attestation verify failed'
    fi
    # A release whose publish workflow is known verifies only against it.
    tag=$(basename "$(dirname "$file")")
    if [[ -f $FAKE/signers/$tag ]]; then
      want="ckm-php/ckm-dev/.github/workflows/$(cat "$FAKE/signers/$tag")"
      [[ $(opt --signer-workflow "$@") == "$want" ]] || fail "attestation verify failed: $tag was attested by $want"
    fi
    ;;
  *) fail "unhandled: $*" ;;
esac
STUB

  cat >"$bin/git" <<'STUB'
#!/usr/bin/env bash
# Fake git: reads only. Any write is logged and refused.
set -u
case "$1 ${2:-}" in
  'status --porcelain') printf '%s' "${FAKE_GIT_STATUS:-}" ;;
  'rev-parse HEAD') printf '%s\n' "${FAKE_LOCAL_HEAD:-$FAKE_HEAD}" ;;
  'show HEAD:catalog/catalog-v1.json') cat "$FAKE/committed.json" ;;
  'log --full-history')
    [[ "$*" == 'log --full-history --format=%H -- catalog/catalog-v1.json' && -z ${FAKE_GIT_LOG_FAIL:-} ]] || exit 128
    cat "$FAKE/history/order"
    ;;
  'show '*':catalog/catalog-v1.json')
    commit=${2%%:*}
    [[ -f $FAKE/history/$commit.json ]] || exit 128
    cat "$FAKE/history/$commit.json"
    ;;
  *)
    printf 'FORBIDDEN git %s\n' "$*" >>"$FAKE/gh.log"
    exit 99
    ;;
esac
STUB

  cat >"$work/home/.cargo/bin/cargo" <<'STUB'
#!/usr/bin/env bash
# Fake cargo: the sandbox's ck-release is already in place. The build must
# name the checkout's own target folder.
set -u
if [ "$*" = "build -q --locked -p ck-release --target-dir $PWD/target" ]; then
  exit 0
fi
printf 'fake cargo: unhandled: %s\n' "$*" >&2
exit 1
STUB

  chmod +x "$bin/gh" "$bin/git" "$work/home/.cargo/bin/cargo"
}

# The sandbox's ck-release: the payload, notes, assets, sign and verify
# behaviours release.sh relies on, each failing on request.
write_ck_stub() {
  cat >"$repo/target/debug/ck-release" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE/ck.log"
fail() { printf 'fake ck-release: %s\n' "$*" >&2; exit 1; }
envelope() { # <payload> <out>
  jq -n --arg payload "$(jq -r -Rs @base64 <"$1")" \
    '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' >"$2"
}
case "$1 ${2:-}" in
  'lock line')
    for pair in $FAKE_PHP_VERSIONS; do
      if [[ ${pair%%=*} == "$3" ]]; then
        printf 'line\t%s\nversion\t%s\nrevision\t1\n' "$3" "${pair#*=}"
        exit 0
      fi
    done
    fail "no PHP line $3"
    ;;
  'notes check')
    [[ -z ${FAKE_NOTES_BAD:-} ]] || fail 'php-8.5.14-ck1.txt: a tab is not allowed'
    printf 'ok: notes\n'
    ;;
  'payload build')
    shift 2
    releases='' sequence='' expires='' out='' notes=''
    while (($#)); do
      case $1 in
        --releases) releases=$2 ;;
        --sequence) sequence=$2 ;;
        --expires) expires=$2 ;;
        --out) out=$2 ;;
        --notes) notes=$2 ;;
        *) fail "unhandled: $1" ;;
      esac
      shift 2
    done
    [[ -z ${FAKE_PAYLOAD_FAIL:-} ]] || fail 'payload build failed'
    if [[ -n ${FAKE_PAYLOAD_WRONG:-} ]]; then
      sequence=$((sequence + 1))
    fi
    runtimes='[]'
    for dir in "$releases"/*/; do
      tag=$(basename "$dir")
      artifacts='[]'
      for f in "$dir"/*.tar.gz; do
        platform=$(basename "$f" .tar.gz)
        platform=${platform#"$tag"-}
        if [[ " ${FAKE_PAYLOAD_DROP:-} " == *" $tag-$platform "* ]]; then
          continue
        fi
        artifacts=$(jq -c --arg os "${platform%-*}" --arg arch "${platform##*-}" --arg tag "$tag" \
          --arg sha "$(sha256sum <"$f" | cut -d' ' -f1)" --argjson size "$(wc -c <"$f")" '. + [{os: $os, arch: $arch,
            url: "https://github.com/ckm-php/ckm-dev/releases/download/\($tag)/\($tag)-\($os)-\($arch).tar.gz",
            sha256: $sha, size: $size, format: "tar.gz"}]' <<<"$artifacts")
      done
      note=''
      if [[ -n $notes && -f $notes/$tag.txt ]]; then
        note=$(cat "$notes/$tag.txt")
      fi
      runtimes=$(jq -c --arg name "${tag%%-*}" --arg version "${tag#*-}" --arg note "$note" \
        --argjson artifacts "$artifacts" '. + [{name: $name, version: $version, license: "Test-only",
          artifacts: $artifacts} + (if $note == "" then {} else {notes: $note} end)]' <<<"$runtimes")
    done
    jq -n --argjson sequence "$sequence" --arg expires "$expires" --argjson runtimes "$runtimes" \
      '{schema: 1, sequence: $sequence, expires: $expires, runtimes: $runtimes}' >"$out"
    ;;
  'assets verify')
    [[ -z ${FAKE_ASSETS_FAIL:-} ]] || fail 'hash mismatch'
    printf 'ok: artifacts match\n'
    ;;
  sign*)
    shift
    payload='' previous='' out=''
    while (($#)); do
      case $1 in
        --payload) payload=$2 ;;
        --previous) previous=$2 ;;
        --out) out=$2 ;;
        *) fail "unhandled: $1" ;;
      esac
      shift 2
    done
    [[ -f $previous ]] || fail "no previous envelope"
    envelope "$payload" "$out"
    ;;
  verify*)
    envelope_file=$2
    payload=${4:-}
    [[ $(jq -r .signature "$envelope_file") == selftest ]] || fail 'the signature does not verify'
    if [[ -n $payload ]]; then
      [[ $(jq -j '.payload | @base64d' "$envelope_file") == "$(cat "$payload")" ]] || fail 'the envelope does not carry the payload'
    fi
    ;;
  *) fail "unhandled: $*" ;;
esac
STUB
  chmod +x "$repo/target/debug/ck-release"
}

# The fake gh's tag_platforms: what the release of <tag> holds.
tag_platforms() { # <tag>
  if [[ -f $FAKE/platforms/$1 ]]; then
    cat "$FAKE/platforms/$1"
  elif [[ $1 =~ ^(mysql|valkey|mailpit|composer|phpmyadmin)- ]]; then
    echo linux-x86_64
  else
    echo "${FAKE_NEW_PLATFORMS:-linux-x86_64}"
  fi
}

# The switch, catalog/platforms.json, in the sandbox checkout.
set_active() { # <JSON array of OS ids>
  printf '{"schema":1,"active":%s}\n' "$1" >"$repo/catalog/platforms.json"
}

# The catalog entry the fake payload build makes for <tag>, without notes:
# a kept entry must match it exactly.
fake_entry() { # <tag>
  local tag=$1 platforms p sha size artifacts='[]'
  platforms=$(tag_platforms "$tag")
  for p in $platforms; do
    sha=$(printf 'fake archive %s %s\n' "$tag" "$p" | sha256sum | cut -d' ' -f1)
    size=$(printf 'fake archive %s %s\n' "$tag" "$p" | wc -c)
    artifacts=$(jq -c --arg os "${p%-*}" --arg arch "${p##*-}" --arg tag "$tag" --arg sha "$sha" \
      --argjson size "$size" '. + [{os: $os, arch: $arch,
        url: "https://github.com/ckm-php/ckm-dev/releases/download/\($tag)/\($tag)-\($os)-\($arch).tar.gz",
        sha256: $sha, size: $size, format: "tar.gz"}]' <<<"$artifacts")
  done
  jq -nc --arg name "${tag%%-*}" --arg version "${tag#*-}" --argjson artifacts "$artifacts" \
    '{name: $name, version: $version, license: "Test-only", artifacts: $artifacts}'
}

# Wraps the checkout's payload in an envelope, and serves and commits it.
publish_payload() {
  jq -n --arg payload "$(jq -r -Rs @base64 <"$repo/catalog/payload-v1.json")" \
    '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' \
    >"$repo/catalog/catalog-v1.json"
  cp "$repo/catalog/catalog-v1.json" "$FAKE/served.json"
  cp "$repo/catalog/catalog-v1.json" "$FAKE/committed.json"
  commit_history "$repo/catalog/catalog-v1.json" >/dev/null
}

# Adds <envelope> to main's history of catalog/catalog-v1.json as its newest
# commit, which `git log` lists first. Prints the commit.
commit_history() { # <envelope> -> the commit
  local n commit
  n=$(($(wc -l <"$FAKE/history/order") + 1))
  commit=$(printf '%040x' "$n")
  cp "$1" "$FAKE/history/$commit.json"
  { printf '%s\n' "$commit"; cat "$FAKE/history/order"; } >"$FAKE/history/order.new"
  mv "$FAKE/history/order.new" "$FAKE/history/order"
  printf '%s\n' "$commit"
}

# The catalog as published today: sequence 2 with PHP 8.5.13 and Nginx
# 1.30.8, as an envelope carrying the committed payload's exact bytes.
write_baseline() {
  jq -n --argjson php "$(fake_entry php-8.5.13-ck1)" --argjson nginx "$(fake_entry nginx-1.30.8-ck1)" \
    '{schema: 1, sequence: 2, expires: "2027-01-01T00:00:00Z", runtimes: [$php, $nginx]}' \
    >"$repo/catalog/payload-v1.json"
  publish_payload
}

reset() {
  rm -rf -- "$state" "$repo" "$FAKE" "$work/home/.ck-dev-keys"
  mkdir -p "$state" "$FAKE/tags" "$FAKE/assets" "$FAKE/platforms" "$FAKE/signers" "$FAKE/history" "$repo/catalog/notes" \
    "$repo/build/php" "$repo/build/nginx" "$repo/build/mysql" "$repo/build/valkey" "$repo/build/mailpit" \
    "$repo/build/composer" "$repo/build/phpmyadmin" \
    "$repo/target/debug" "$repo/crates/ck-core/src/catalog"
  cp "$REPO_ROOT/release.sh" "$repo/release.sh"
  # The real files, so the version and MIN_SEQUENCE are read from their real
  # layout; only the version is changed, to prove it is the one read.
  sed -E "s/^version = \"[^\"]*\"$/version = \"$FAKE_APP_VERSION\"/" "$REPO_ROOT/Cargo.toml" >"$repo/Cargo.toml"
  cp "$REPO_ROOT/crates/ck-core/src/catalog/trust.rs" "$repo/crates/ck-core/src/catalog/trust.rs"
  cp "$REPO_ROOT/build/php/plan-matrix.sh" "$repo/build/php/"
  cp "$REPO_ROOT/build/platforms.sh" "$repo/build/"
  # Today's switch (D37): Linux only. The tags published before it keep
  # their two archives, so every scenario signs a mixed catalog.
  set_active '["linux"]'
  printf 'linux-x86_64 macos-aarch64\n' >"$FAKE/platforms/php-8.5.13-ck1"
  printf 'linux-x86_64 macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
  cp -R "$REPO_ROOT/build/php/lib" "$repo/build/php/lib"
  cp "$REPO_ROOT/catalog/php-lines.json" "$REPO_ROOT/catalog/sources.lock.json" "$repo/catalog/"
  cp "$REPO_ROOT/catalog/notes/README.md" "$repo/catalog/notes/"
  for tag in "$PHP_TAG" "$PHP84_TAG" "$NGINX_TAG" "$MYSQL_TAG" "$VALKEY_TAG" "$MAILPIT_TAG" "$COMPOSER_TAG" \
    "$PHPMYADMIN_TAG"; do
    printf 'Test notes for %s.\n' "$tag" >"$repo/catalog/notes/$tag.txt"
  done
  printf '%s\n' "${NGINX_TAG#nginx-}" >"$repo/build/nginx/version"
  printf '%s\n' "${MYSQL_TAG#mysql-}" >"$repo/build/mysql/version"
  printf '%s\n' "${VALKEY_TAG#valkey-}" >"$repo/build/valkey/version"
  printf '%s\n' "${MAILPIT_TAG#mailpit-}" >"$repo/build/mailpit/version"
  printf '%s\n' "${COMPOSER_TAG#composer-}" >"$repo/build/composer/version"
  printf '%s\n' "${PHPMYADMIN_TAG#phpmyadmin-}" >"$repo/build/phpmyadmin/version"
  write_ck_stub
  : >"$FAKE/gh.log"
  : >"$FAKE/ck.log"
  printf '1000\n' >"$FAKE/counter"
  : >"$FAKE/history/order"
  printf '[]\n' >"$FAKE/runs.json"
  jq -n '[{id: 1, tag_name: "php-8.5.13-ck1", name: "PHP 8.5.13-ck1", draft: false},
          {id: 2, tag_name: "nginx-1.30.8-ck1", name: "Nginx 1.30.8-ck1", draft: false}]' \
    >"$FAKE/releases.json"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/php-8.5.13-ck1"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/nginx-1.30.8-ck1"
  write_baseline
  export FAKE_HEAD=$HEAD_A
  unset FAKE_LOCAL_HEAD FAKE_GIT_STATUS FAKE_FAIL_WORKFLOWS FAKE_PENDING_WORKFLOWS \
    FAKE_VIEW_SHA FAKE_CREATED_AT FAKE_KILL_AFTER_DISPATCH FAKE_DISPATCH_FAIL \
    FAKE_DUP_DISPATCH FAKE_STRANGER_DISPATCH FAKE_WORKFLOW_NOISE FAKE_EXTRA_FOLDER \
    FAKE_PUBLISH_DRAFT FAKE_UPLOAD_FAIL_ONCE FAKE_ATTEST_FAIL FAKE_NOTES_BAD \
    FAKE_PAYLOAD_FAIL FAKE_PAYLOAD_WRONG FAKE_PAYLOAD_DROP FAKE_ASSETS_FAIL GH_ENV_JSON FAKE_DISPATCH_AT \
    CK_RELEASE_MAX_POLLS FAKE_DESKTOP_DEB FAKE_DESKTOP_INSTALL FAKE_DESKTOP_DRAFT_JOB \
    FAKE_DRAFT_OTHER_DEB FAKE_DRAFT_BAD_SUMS FAKE_DRAFT_EXTRA_ASSET FAKE_DRAFT_DECOY \
    FAKE_DRAFT_NOT_DRAFT FAKE_ARTIFACT_EXTRA FAKE_NEW_PLATFORMS FAKE_GIT_LOG_FAIL FAKE_SWITCH_ON_PUBLISH
}

# The owner's passphrase-free default key A (D28): a throwaway key, so the
# command signs by itself.
plant_key() {
  mkdir -p "$work/home/.ck-dev-keys"
  openssl genpkey -algorithm ed25519 -out "$work/home/.ck-dev-keys/ck-catalog-key-a.pem" 2>/dev/null
  chmod 600 "$work/home/.ck-dev-keys/ck-catalog-key-a.pem"
}

# The owner's offline sign in a second terminal: an envelope carrying the
# prepared payload, written once the payload has changed.
start_signer() {
  (
    before=$(sha256sum "$repo/catalog/payload-v1.json" | cut -d' ' -f1)
    for _ in $(seq 1 300); do
      sleep 0.1
      now=$(sha256sum "$repo/catalog/payload-v1.json" | cut -d' ' -f1)
      if [ "$now" != "$before" ]; then
        sleep 0.3
        jq -n --arg payload "$(jq -r -Rs @base64 <"$repo/catalog/payload-v1.json")" \
          '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' \
          >"$repo/catalog/catalog-v1.json.tmp"
        mv "$repo/catalog/catalog-v1.json.tmp" "$repo/catalog/catalog-v1.json"
        exit 0
      fi
    done
    exit 1
  ) &
  SIGNER_PID=$!
}

wait_signer() {
  if [[ -n $SIGNER_PID ]]; then
    wait "$SIGNER_PID" 2>/dev/null || true
    SIGNER_PID=''
  fi
}

payload_runtimes() {
  jq -r '[.runtimes[] | "\(.name)-\(.version)"] | sort | join(",")' "$repo/catalog/payload-v1.json"
}

baseline_payload_sha() {
  jq -j '.payload | @base64d' "$FAKE/served.json" | sha256sum | cut -d' ' -f1
}

payload_sha() {
  sha256sum "$repo/catalog/payload-v1.json" | cut -d' ' -f1
}

# Lines of a script that name a step anywhere but in its definition or in a
# driver case arm `phase) step_x ;;`: a step in a condition, a list or a
# command substitution runs with errexit off.
conditional_step_calls() { # <file>
  grep -nE '(^|[^a-z_])step_[a-z_]+' "$1" |
    grep -vE '^[0-9]+:step_[a-z_]+\(\) \{$' |
    grep -vE '^[0-9]+:[[:space:]]+[a-z-]+\) step_[a-z_]+ ;;$' |
    grep -vE '^[0-9]+:[[:space:]]*#' || true
}

# ------------------------------------------------------------- scenarios

write_stubs
export PATH="$bin:$PATH"
export HOME="$work/home"
export CK_RELEASE_STATE_DIR="$state"
export CK_RELEASE_POLL_SECONDS=0.02
export CK_RELEASE_FIND_TRIES=3
export CK_RELEASE_SIGN_WAIT=1
export FAKE_PHP_VERSIONS="8.5=${PHP_TAG#php-} 8.4=${PHP84_TAG#php-} 8.3=8.3.38-ck1"

# --- No step is called in a conditional context. The checker first proves it
# catches each form, then runs on the real command.
planted="$work/planted.sh"
cat >"$planted" <<'EOF'
step_good() {
  :
}
      new) step_good ;;
  step_a && step_b
  if step_c; then :; fi
  x=$(step_d)
  ! step_e
  until step_f; do :; done
  step_g || true
EOF
planted_hits=$(conditional_step_calls "$planted" | grep -c . || true)
assert_equals "the step checker catches every conditional form" "$planted_hits" 6
assert_equals "release.sh calls no step in a conditional context" \
  "$(conditional_step_calls "$REPO_ROOT/release.sh")" ''
# The calls above the driver run as plain statements too: a condition
# around any of them would turn errexit off for every step below it.
plain_calls_off() { # <file> -> lines that call the entry functions otherwise
  {
    grep -nE '(^|[^a-z_])(configure_job|load_state|apply_mode|drive)([^a-z_]|$)' "$1" |
      grep -vE '^[0-9]+:(configure_job|load_state|apply_mode|drive)\(\) \{$' |
      grep -vE '^[0-9]+:[[:space:]]*(configure_job|load_state|apply_mode|drive)$'
    grep -nE '(^|[;&|!(]|if|until|while)[[:space:]]*main "\$@"' "$1" | grep -vE '^[0-9]+:main "\$@"$'
  } | grep -vE '^[0-9]+:[[:space:]]*#' || true
}
printf 'drive() {\n  :\n}\n  drive\n  if drive; then :; fi\nmain "$@" || exit 1\n' >"$planted"
assert_equals "the entry checker catches a conditional call" "$(plain_calls_off "$planted" | grep -c . || true)" 2
assert_equals "release.sh calls its entry functions as plain statements" \
  "$(plain_calls_off "$REPO_ROOT/release.sh")" ''
steps_defined=$(grep -cE '^step_[a-z_]+\(\) \{$' "$REPO_ROOT/release.sh")
steps_called=$(grep -cE '^[[:space:]]+[a-z-]+\) step_[a-z_]+ ;;$' "$REPO_ROOT/release.sh")
assert_equals "the driver calls every step exactly once" "$steps_called" "$steps_defined"

# --- The old conductor's state archives itself; the job starts fresh.
reset
jq -n '{version: 2, component: "php", phase: "published"}' >"$state/release-state.json"
must_pass "a version-2 state does not block a job" php 8.5 --build-only
assert_contains "the old state is archived with what it held" "$OUT" 'php release at phase published'
check "the old state file is kept beside the jobs" exists_glob "$state/release-state.json.bak-*"
assert_equals "the job state is version 3" "$(jstate php-8.5 .version)" 3

# --- A PHP release end to end, signed by the default key (D28).
reset
plant_key
must_pass "php 8.5 runs to the checked catalog in one command" php 8.5
assert_contains "CI is checked at main's head" "$(cat "$FAKE/gh.log.raw")" \
  "run list -R ckm-php/ckm-dev --workflow ci.yml --branch main --event push"
nonce=$(jstate php-8.5 .build_nonce)
assert_contains "the clean build carries the line, the OSes and the request" "$(gh_log)" \
  "workflow run php-build.yml -R ckm-php/ckm-dev --ref main -f clean=true -f lines=8.5 -f oses=linux -f request=$nonce"
build_run=$(jstate php-8.5 .build_run_id)
assert_contains "the candidate comes from the recorded build" "$(gh_log)" "run download $build_run -n release-set"
assert_contains "the publish gets that build and commit" "$(gh_log)" \
  "workflow run php-publish.yml -R ckm-php/ckm-dev --ref main -f run_id=$build_run -f commit=$HEAD_A -f request="
assert_equals "one build, one publish, one check" \
  "$(log_count 'workflow run php-build.yml') $(log_count 'workflow run php-publish.yml') $(log_count 'workflow run catalog-check.yml')" '1 1 1'
assert_contains "the new release attests against php-publish" "$(gh_log)" \
  "attest $PHP_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/php-publish.yml refs/heads/main"
assert_contains "the listed nginx release attests against nginx-publish" "$(gh_log)" \
  "attest nginx-1.30.8-ck1-macos-aarch64.tar.gz ckm-php/ckm-dev/.github/workflows/nginx-publish.yml"
assert_contains "payload build reads the notes folder" "$(ck_log)" "--notes catalog/notes"
assert_equals "the new runtime carries its notes" \
  "$(jq -r --arg v "${PHP_TAG#php-}" '.runtimes[] | select(.version == $v) | .notes' "$repo/catalog/payload-v1.json")" \
  "Test notes for $PHP_TAG."
assert_equals "the payload is the whole set at the next sequence" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "3 nginx-1.30.8-ck1,php-8.5.13-ck1,$PHP_TAG"
assert_equals "a mixed catalog: the old tags keep two archives, the new one holds Linux only" \
  "$(jq -r '[.runtimes[] | "\(.name)-\(.version)=\([.artifacts[] | .os] | sort | join("+"))"] | sort | join(" ")' \
    "$repo/catalog/payload-v1.json")" \
  "nginx-1.30.8-ck1=linux+macos php-8.5.13-ck1=linux+macos $PHP_TAG=linux"
assert_contains "the default key signs" "$OUT" 'signing with the default key A (D28)'
assert_contains "the signed catalog is uploaded" "$(gh_log)" 'release upload catalog-v1'
assert_equals "GitHub serves the signed catalog" "$(cmp -s "$FAKE/served.json" "$repo/catalog/catalog-v1.json" && echo same)" same
assert_contains "the check runs in run mode" "$(gh_log)" 'workflow run catalog-check.yml -R ckm-php/ckm-dev --ref main -f mode=run -f request='
assert_contains "green banner" "$OUT" 'CATALOG CHECK GREEN.'
assert_contains "the commit hint names the release and the two files" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (php ${PHP_TAG#php-})\" -- catalog/payload-v1.json catalog/catalog-v1.json"
assert_equals "the job is done and holds no marker" "$(jstate php-8.5 .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'done free'
assert_absent "no git writes" "$(gh_log)" 'FORBIDDEN'
must_refuse "--restart is refused after publishing" 'is published; --restart is refused' php 8.5 --restart
run_release php 8.5
assert_contains "the same command repeats the hint until the push" "$OUT" 'CATALOG CHECK GREEN.'
export FAKE_HEAD=$HEAD_B
must_refuse "after the push the done job archives itself and the next build of the same tag is refused" \
  "a release or draft for $PHP_TAG already exists" php 8.5
assert_contains "the archive is noted" "$OUT" 'is complete and main has moved on'

# --- Nginx, signed in a second terminal while the command waits.
reset
start_signer
export CK_RELEASE_SIGN_WAIT=30
must_pass "nginx waits for the offline sign and finishes" nginx
export CK_RELEASE_SIGN_WAIT=1
wait_signer
assert_contains "the sign block runs from the checkout with the key on stdin" "$OUT" \
  "ck-release sign --payload catalog/payload-v1.json --key -"
assert_contains "the sign block starts in the checkout" "$OUT" "cd $repo"
assert_contains "the nginx build carries only the request" "$(gh_log)" \
  "workflow run nginx-build.yml -R ckm-php/ckm-dev --ref main -f request="
assert_contains "nginx's candidate is named by run attempt" "$(gh_log)" "-n nginx-release-set-1"
assert_contains "the new nginx attests against nginx-publish" "$(gh_log)" \
  "attest $NGINX_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/nginx-publish.yml"
assert_equals "the nginx payload holds the whole set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1"
assert_contains "green banner" "$OUT" 'CATALOG CHECK GREEN.'

# --- MySQL: Linux only, one archive.
reset
plant_key
must_pass "mysql runs to the checked catalog" mysql
assert_contains "mysql's candidate is named by run attempt" "$(gh_log)" "-n mysql-release-set-1"
assert_equals "five archives attest in the mysql set" "$(log_count 'attest ')" 5
assert_equals "every attestation check requires the main ref" "$(log_count '.yml refs/heads/main')" 5
assert_equals "the mysql payload holds the whole set" "$(payload_runtimes)" \
  "$MYSQL_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"

# --- Valkey: its own build and publish pair, Linux only.
reset
plant_key
must_pass "valkey runs to the checked catalog" valkey
nonce=$(jstate valkey .build_nonce)
assert_contains "the valkey build carries only the request" "$(gh_log)" \
  "workflow run valkey-build.yml -R ckm-php/ckm-dev --ref main -f request=$nonce"
build_run=$(jstate valkey .build_run_id)
assert_contains "valkey's candidate is named by run attempt" "$(gh_log)" "run download $build_run -n valkey-release-set-1"
assert_contains "the valkey publish gets that build and commit" "$(gh_log)" \
  "workflow run valkey-publish.yml -R ckm-php/ckm-dev --ref main -f run_id=$build_run -f commit=$HEAD_A -f request="
assert_contains "the new valkey attests against valkey-publish" "$(gh_log)" \
  "attest $VALKEY_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/valkey-publish.yml refs/heads/main"
assert_equals "the valkey payload holds the whole set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,php-8.5.13-ck1,$VALKEY_TAG"
assert_equals "the new valkey holds Linux only" \
  "$(jq -r '.runtimes[] | select(.name == "valkey") | [.artifacts[] | "\(.os)-\(.arch)"] | join(" ")' \
    "$repo/catalog/payload-v1.json")" linux-x86_64
assert_contains "the valkey commit hint" "$OUT" "catalog sequence 3 (valkey ${VALKEY_TAG#valkey-})"

# --- Mailpit: the shared repack pair, with the runtime's name on both
# dispatches; its release attests against repack-publish.yml only.
reset
plant_key
must_pass "mailpit runs to the checked catalog" mailpit
nonce=$(jstate mailpit .build_nonce)
assert_contains "the repack build names mailpit" "$(gh_log)" \
  "workflow run repack-build.yml -R ckm-php/ckm-dev --ref main -f name=mailpit -f request=$nonce"
build_run=$(jstate mailpit .build_run_id)
assert_contains "mailpit's candidate is named by its name and run attempt" "$(gh_log)" \
  "run download $build_run -n mailpit-release-set-1"
assert_contains "the repack publish names mailpit and gets that build" "$(gh_log)" \
  "workflow run repack-publish.yml -R ckm-php/ckm-dev --ref main -f name=mailpit -f run_id=$build_run -f commit=$HEAD_A -f request="
assert_contains "the new mailpit attests against repack-publish" "$(gh_log)" \
  "attest $MAILPIT_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/repack-publish.yml refs/heads/main"
assert_equals "the mailpit payload holds the whole set" "$(payload_runtimes)" \
  "$MAILPIT_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"
assert_contains "the mailpit commit hint" "$OUT" "catalog sequence 3 (mailpit ${MAILPIT_TAG#mailpit-})"
publish_payload
export FAKE_HEAD=$HEAD_B
must_pass "a re-sign attests the listed mailpit against repack-publish" re-sign
assert_equals "the re-sign keeps mailpit" "$(payload_runtimes)" "$MAILPIT_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"
publish_payload
export FAKE_HEAD=$HEAD_C
printf 'mailpit-publish.yml\n' >"$FAKE/signers/$MAILPIT_TAG"
must_refuse "a mailpit release attested by another workflow is refused" \
  "the attestation of $MAILPIT_TAG-linux-x86_64.tar.gz does not verify against repack-publish.yml" re-sign
assert_equals "nothing more is uploaded" "$(log_count 'release upload')" 2

# --- Composer and phpMyAdmin: the same repack pair under their own names;
# each catalog entry is one Linux archive attested against repack-publish.
for name in composer phpmyadmin; do
  reset
  plant_key
  # Read after reset, which loops over the tags in its own `tag`.
  case $name in
    composer) repack_tag=$COMPOSER_TAG ;;
    phpmyadmin) repack_tag=$PHPMYADMIN_TAG ;;
  esac
  must_pass "$name runs to the checked catalog" "$name"
  nonce=$(jstate "$name" .build_nonce)
  assert_contains "the repack build names $name" "$(gh_log)" \
    "workflow run repack-build.yml -R ckm-php/ckm-dev --ref main -f name=$name -f request=$nonce"
  build_run=$(jstate "$name" .build_run_id)
  assert_contains "$name's candidate is named by its name and run attempt" "$(gh_log)" \
    "run download $build_run -n $name-release-set-1"
  assert_contains "the repack publish names $name and gets that build" "$(gh_log)" \
    "workflow run repack-publish.yml -R ckm-php/ckm-dev --ref main -f name=$name -f run_id=$build_run -f commit=$HEAD_A -f request="
  assert_contains "the new $name attests against repack-publish" "$(gh_log)" \
    "attest $repack_tag-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/repack-publish.yml refs/heads/main"
  assert_equals "the $name payload holds the whole set" "$(payload_runtimes)" \
    "$(printf '%s\n' "$repack_tag" nginx-1.30.8-ck1 php-8.5.13-ck1 | LC_ALL=C sort | paste -sd ,)"
  assert_equals "the new $name holds Linux only" \
    "$(jq -r --arg name "$name" '.runtimes[] | select(.name == $name) | [.artifacts[] | "\(.os)-\(.arch)"] | join(" ")' \
      "$repo/catalog/payload-v1.json")" linux-x86_64
  assert_contains "the $name commit hint" "$OUT" "catalog sequence 3 ($name ${repack_tag#"$name"-})"
  publish_payload
  export FAKE_HEAD=$HEAD_B
  printf '%s-publish.yml\n' "$name" >"$FAKE/signers/$repack_tag"
  must_refuse "a $name release attested by another workflow is refused" \
    "the attestation of $repack_tag-linux-x86_64.tar.gz does not verify against repack-publish.yml" re-sign
done

reset
set_active '["linux","macos"]'
must_pass "with macOS active, mailpit still builds Linux only" mailpit --build-only
must_pass "and valkey too" valkey --build-only
must_pass "and composer too" composer --build-only
must_pass "and phpmyadmin too" phpmyadmin --build-only

# --- The platform switch (D37). A new release holds exactly the active
# platforms; a release already in the catalog keeps the archives it was
# published with: one or more, each a platform its runtime is built for, and
# its entry exactly the published one.
reset
printf 'linux-x86_64 macos-aarch64\n' >"$FAKE/platforms/$PHP_TAG"
must_refuse "a candidate with a stray macOS archive is refused" \
  'the candidate holds linux-x86_64, macos-aarch64, not exactly the active platforms of catalog/platforms.json: linux-x86_64' \
  php 8.5 --build-only
assert_equals "nothing is published from it" "$(log_count 'workflow run php-publish.yml')" 0
reset
printf 'macos-aarch64\n' >"$FAKE/platforms/$NGINX_TAG"
must_refuse "a one-archive candidate of the wrong platform is refused" \
  'the candidate holds macos-aarch64, not exactly the active platforms' nginx --build-only
reset
printf 'linux-x86_64 windows-x86_64\n' >"$FAKE/platforms/$PHP_TAG"
must_refuse "a candidate with an archive its runtime is not built for is refused" \
  'the candidate holds linux-x86_64, windows-x86_64, not exactly the active platforms' php 8.5 --build-only

# A kept release whose archives no longer match its published entry is
# refused before the sign, in a runtime job as in a catalog operation.
reset
plant_key
printf 'macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
must_refuse "a kept tag that lost an archive is refused in a php job" \
  'a kept runtime differs from the published catalog' php 8.5
assert_equals "the php job holds before the payload" "$(jstate php-8.5 .phase)" catalog-pinned
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0
reset
plant_key
: >"$FAKE/platforms/nginx-1.30.8-ck1"
must_refuse "a kept tag with no archive is refused" 'nginx-1.30.8-ck1 holds no archives' re-sign
reset
plant_key
set_active '["linux","macos"]'
printf 'linux-x86_64 windows-x86_64\n' >"$FAKE/platforms/php-8.5.13-ck1"
write_baseline
must_refuse "a kept tag with an archive its runtime is not built for is refused" \
  'release php-8.5.13-ck1 holds a windows-x86_64 archive' re-sign
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0

# A missing or broken switch refuses before any GitHub call.
reset
printf '{"schema":1,"active":[]}\n' >"$repo/catalog/platforms.json"
must_refuse "an empty switch is refused" 'cannot read catalog/platforms.json' php 8.5
check "the refusal makes no GitHub call" test ! -s "$FAKE/gh.log.raw"
check "and starts no job" test ! -e "$state/jobs/php-8.5.json"
printf 'not json\n' >"$repo/catalog/platforms.json"
must_refuse "a malformed switch is refused" 'cannot read catalog/platforms.json' nginx
rm -f -- "$repo/catalog/platforms.json"
must_refuse "a missing switch refuses a runtime job" 'cannot read catalog/platforms.json' mysql
must_refuse "and a catalog operation" 'cannot read catalog/platforms.json' re-sign
check "none of them makes a GitHub call" test ! -s "$FAKE/gh.log.raw"

# Bringing macOS back is the switch edit alone: the two-OS path builds and
# signs, MySQL stays Linux only, and the Linux-only releases already in the
# catalog stay valid for a re-sign, a withdraw and the next two-OS release.
reset
plant_key
set_active '["linux","macos"]'
export FAKE_NEW_PLATFORMS='linux-x86_64 macos-aarch64'
must_pass "with macOS active, php 8.5 runs to the checked catalog" php 8.5
assert_contains "the clean build names both OSes" "$(gh_log)" '-f lines=8.5 -f oses=linux macos -f request='
assert_equals "the new release holds both archives" \
  "$(jq -r --arg v "${PHP_TAG#php-}" '.runtimes[] | select(.version == $v) | [.artifacts[] | .os] | sort | join("+")' \
    "$repo/catalog/payload-v1.json")" 'linux+macos'
reset
plant_key
set_active '["linux","macos"]'
must_pass "with macOS active, mysql still builds Linux only" mysql --build-only
reset
plant_key
set_active '["linux","macos"]'
must_refuse "with macOS active, a Linux-only candidate is refused" \
  'the candidate holds linux-x86_64, not exactly the active platforms of catalog/platforms.json: linux-x86_64, macos-aarch64' \
  php 8.5 --build-only
# The new release is held to the switch again before the catalog: a two-OS
# candidate resumed after macOS was paused again is not signed. The publish
# before it does not recheck the switch, so the release is published and the
# job stops before it takes the catalog marker: a re-sign still runs, and
# putting the switch back lets the job finish.
reset
plant_key
set_active '["linux","macos"]'
export FAKE_NEW_PLATFORMS='linux-x86_64 macos-aarch64'
must_pass "a two-OS candidate is built while macOS is active" php 8.5 --build-only
set_active '["linux"]'
must_refuse "resumed under a Linux-only switch, the new release is refused before the catalog" \
  "the platform switch changed after this build: $PHP_TAG holds linux-x86_64, macos-aarch64, and catalog/platforms.json now asks for linux-x86_64; put catalog/platforms.json back" \
  php 8.5
assert_equals "the job stays published and the marker free" \
  "$(jstate php-8.5 .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'published free'
must_refuse "--restart is refused there, as the refusal says" 'is published; --restart is refused' php 8.5 --restart
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0
must_pass "a re-sign still runs after the refusal" re-sign
assert_equals "the re-sign keeps the set" "$(payload_runtimes)" 'nginx-1.30.8-ck1,php-8.5.13-ck1'
publish_payload
export FAKE_HEAD=$HEAD_B
set_active '["linux","macos"]'
must_pass "with the switch put back, the job finishes" php 8.5
assert_equals "the new release holds both archives" \
  "$(jq -r --arg v "${PHP_TAG#php-}" '.runtimes[] | select(.version == $v) | [.artifacts[] | .os] | sort | join("+")' \
    "$repo/catalog/payload-v1.json")" 'linux+macos'
# The switch is read again within one run: an edit while the publish runs
# stops the job before the catalog, as an edit between runs does.
reset
plant_key
export FAKE_SWITCH_ON_PUBLISH='["linux","macos"]'
must_refuse "a switch edited while the publish runs is caught in the same run" \
  "the platform switch changed after this build: $PHP_TAG holds linux-x86_64, and catalog/platforms.json now asks for linux-x86_64, macos-aarch64" \
  php 8.5
assert_equals "the job stays published and the marker free" \
  "$(jstate php-8.5 .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'published free'
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0
unset FAKE_SWITCH_ON_PUBLISH
# linux_only_catalog: both published tags Linux only, as releases built
# while macOS was paused, and the catalog listing them so.
linux_only_catalog() {
  reset
  plant_key
  set_active '["linux","macos"]'
  printf 'linux-x86_64\n' >"$FAKE/platforms/php-8.5.13-ck1"
  printf 'linux-x86_64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
  write_baseline
}
linux_only_catalog
must_pass "with macOS active, a re-sign keeps the Linux-only releases" re-sign
assert_equals "the re-sign keeps the set" "$(payload_runtimes)" 'nginx-1.30.8-ck1,php-8.5.13-ck1'
linux_only_catalog
must_pass "with macOS active, a Linux-only release can be withdrawn" withdraw php 8.5.13-ck1 --last
assert_equals "the withdraw keeps the other Linux-only release" "$(payload_runtimes)" 'nginx-1.30.8-ck1'
linux_only_catalog
export FAKE_NEW_PLATFORMS='linux-x86_64 macos-aarch64'
must_pass "with macOS active, the next php release carries both archives beside the Linux-only ones" php 8.5
assert_equals "a mixed catalog: the new release holds both, the kept ones Linux only" \
  "$(jq -r '[.runtimes[] | "\(.name)-\(.version)=\([.artifacts[] | .os] | sort | join("+"))"] | sort | join(" ")' \
    "$repo/catalog/payload-v1.json")" \
  "nginx-1.30.8-ck1=linux php-8.5.13-ck1=linux $PHP_TAG=linux+macos"

# --- A re-sign: no build, no publish; an upload that fails after the
# automatic sign is retried by the same command, and --restart is refused once
# signed.
reset
plant_key
export FAKE_UPLOAD_FAIL_ONCE=1
must_refuse "a failed upload stops the re-sign" 'run the same command again to retry it' re-sign
assert_equals "the signed re-sign waits at the upload" "$(jstate catalog-op .phase)" catalog-signed
check "the failed upload took the served catalog with it" test ! -e "$FAKE/served.json"
assert_equals "the job recorded the catalog it started uploading over" \
  "$(jstate catalog-op .upload_started)" "$(jstate catalog-op .baseline_sha)"
must_refuse "--restart is refused once signed" 'is signed; --restart is refused' re-sign --restart
must_pass "the same command uploads over the missing catalog and finishes" re-sign
assert_equals "the upload was tried twice" "$(log_count 'release upload catalog-v1')" 2
assert_equals "it reached the catalog check" "$(log_count 'workflow run catalog-check.yml')" 1
assert_equals "the re-sign keeps the set" "$(payload_runtimes)" 'nginx-1.30.8-ck1,php-8.5.13-ck1'
assert_equals "a re-sign dispatches nothing but the catalog check" \
  "$(grep '^workflow run' "$FAKE/gh.log" | grep -vc 'catalog-check.yml' || true)" 0
assert_contains "the re-sign commit hint" "$OUT" 'catalog sequence 3 (re-sign)'

# --- A missing published catalog this job did not start uploading over is not
# replaced: no recorded upload, one over another baseline, or a committed
# catalog that is no longer the baseline.
reset
plant_key
export FAKE_UPLOAD_FAIL_ONCE=1
must_refuse "a failed upload stops the re-sign again" 'run the same command again to retry it' re-sign
jq 'del(.upload_started)' "$state/jobs/catalog-op.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/catalog-op.json"
must_refuse "a missing catalog with no recorded upload is refused" 'holds no uploaded catalog-v1.json' re-sign
jq '.upload_started = "0000"' "$state/jobs/catalog-op.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/catalog-op.json"
must_refuse "a missing catalog with another recorded upload is refused" 'holds no uploaded catalog-v1.json' re-sign
jq --arg sha "$(jstate catalog-op .baseline_sha)" '.upload_started = $sha' "$state/jobs/catalog-op.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/catalog-op.json"
printf '{"newer": true}\n' >"$FAKE/committed.json"
must_refuse "a missing catalog over a newer committed catalog is refused" \
  'the committed catalog/catalog-v1.json is no longer the one this job signed on' re-sign
assert_equals "no refusal uploads" "$(log_count 'release upload catalog-v1')" 1
assert_equals "the refused job stays at the upload" "$(jstate catalog-op .phase)" catalog-signed

# --- A catalog operation keeps every other entry exactly as published: a
# published entry whose artifact hash differs from its release is refused
# before the sign.
reset
plant_key
jq '(.runtimes[] | select(.name == "nginx") | .artifacts[0].sha256) =
    "0000000000000000000000000000000000000000000000000000000000000000"' \
  "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
publish_payload
before=$(payload_sha)
must_refuse "a re-sign over a changed entry is refused" 'a kept runtime differs from the published catalog' re-sign
assert_equals "the re-sign holds before the payload" "$(jstate catalog-op .phase)" catalog-pinned
assert_absent "nothing is signed" "$(ck_log)" 'sign'
assert_equals "catalog/payload-v1.json is untouched" "$(payload_sha)" "$before"

# --- An unsigned catalog: the wait ends with the way out, and the job resumes
# at the sign.
reset
must_refuse "without a sign the wait ends" 'the catalog is not signed yet' mysql
assert_equals "the job waits at the sign" "$(jstate mysql .phase)" catalog-prepared
assert_absent "nothing is uploaded unsigned" "$(gh_log)" 'release upload'
plant_key
must_pass "with the key in place the same command finishes" mysql
assert_equals "nothing is built or published twice" \
  "$(log_count 'workflow run mysql-build.yml') $(log_count 'workflow run mysql-publish.yml')" '1 1'

# --- A failed attestation, payload build, set check or assets verify gives no
# sign, no upload, no check and no green banner, and leaves the committed
# payload untouched.
for failure in FAKE_ATTEST_FAIL FAKE_PAYLOAD_FAIL FAKE_PAYLOAD_WRONG FAKE_ASSETS_FAIL; do
  reset
  plant_key
  before=$(payload_sha)
  export "$failure=1"
  must_refuse "$failure: the job stops" 'release: error:' php 8.5
  assert_absent "$failure: no green banner" "$OUT" 'GREEN'
  assert_absent "$failure: no sign" "$(ck_log)" 'sign'
  assert_absent "$failure: no upload" "$(gh_log)" 'release upload'
  assert_absent "$failure: no catalog check" "$(gh_log)" 'catalog-check.yml'
  assert_equals "$failure: the job holds before the payload" "$(jstate php-8.5 .phase)" catalog-pinned
  assert_equals "$failure: catalog/payload-v1.json is untouched" "$(payload_sha)" "$before"
done
# The payload's own platform rule, behind the release checks: the new entry
# without an active platform, or a kept entry with no artifact, is never
# signed; a kept entry that lost one differs from the published catalog.
payload_drop() { # <what> <expected reason> <archives to drop> <job...>
  local what=$1 reason=$2 drop=$3 before
  shift 3
  reset
  plant_key
  before=$(payload_sha)
  export FAKE_PAYLOAD_DROP=$drop
  must_refuse "$what" "$reason" "$@"
  assert_absent "$what: it is not signed" "$(ck_log)" 'sign'
  assert_absent "$what: or uploaded" "$(gh_log)" 'release upload'
  assert_equals "$what: catalog/payload-v1.json is untouched" "$(payload_sha)" "$before"
  unset FAKE_PAYLOAD_DROP
}
payload_drop "a new payload entry without its Linux artifact is refused" \
  'the new release with exactly the active platforms' "$PHP_TAG-linux-x86_64" php 8.5
payload_drop "a kept payload entry with no artifact is refused" \
  'every other with one or more known ones' 'php-8.5.13-ck1-linux-x86_64 php-8.5.13-ck1-macos-aarch64' re-sign
payload_drop "a kept payload entry without one of its artifacts is refused" \
  'a kept runtime differs from the published catalog' php-8.5.13-ck1-linux-x86_64 re-sign

# --- Killed between the dispatch and recording its run, the next command
# finds the run by its request id and dispatches nothing.
reset
export FAKE_KILL_AFTER_DISPATCH=php-build.yml
run_release php 8.5 --build-only
assert_equals "the command was killed after the dispatch" "$STATUS" 137
nonce=$(jstate php-8.5 .build_nonce)
assert_equals "the request id was recorded before the dispatch, the run was not" \
  "$([[ $nonce =~ ^req-[0-9a-f]{16}$ ]] && echo yes) $(jstate php-8.5 '.build_run_id // ""')" 'yes '
unset FAKE_KILL_AFTER_DISPATCH
must_pass "the next command picks up the killed dispatch" php 8.5 --build-only
assert_contains "it says it found the run" "$OUT" "found php-build.yml run"
assert_equals "no second build was dispatched" "$(log_count 'workflow run php-build.yml')" 1
assert_equals "the recorded run carries the request" \
  "$(jq -r --arg n "$nonce" '.[] | select(.displayTitle == "PHP build \($n)") | .databaseId | tostring' "$FAKE/runs.json")" \
  "$(jstate php-8.5 .build_run_id)"

# A dispatch that never reached GitHub is sent again with the same request.
reset
export FAKE_DISPATCH_FAIL=php-build.yml
must_refuse "a failed dispatch stops" 'cannot dispatch php-build.yml' php 8.5 --build-only
first=$(jstate php-8.5 .build_nonce)
unset FAKE_DISPATCH_FAIL
must_pass "the next command dispatches again" php 8.5 --build-only
assert_equals "with the same request id" "$(grep -c -- "-f request=$first" "$FAKE/gh.log")" 2

# --- An older run and a concurrent stranger's run are never adopted; of two
# runs with one id, the oldest wins.
reset
jq -n --arg head "$HEAD_A" '[{databaseId: 50, workflow: "php-build.yml", displayTitle: "PHP build ",
  headSha: $head, createdAt: "2026-01-01T00:00:00Z", tag: "php-8.5.14-ck1", buildRun: "",
  views: 0, status: "completed", conclusion: "success"}]' >"$FAKE/runs.json"
export FAKE_STRANGER_DISPATCH=php-build.yml FAKE_WORKFLOW_NOISE=1
must_pass "a stranger's run beside ours does not confuse the lookup" php 8.5 --build-only
ours=$(jstate php-8.5 .build_run_id)
assert_equals "the run with our request id is recorded" \
  "$(jq -r --argjson id "$ours" '.[] | select(.databaseId == $id) | .displayTitle' "$FAKE/runs.json")" \
  "PHP build $(jstate php-8.5 .build_nonce)"
check "neither the stale run nor the newer stranger is adopted" \
  test "$ours" != 50 -a "$ours" -lt "$(cat "$FAKE/counter")"
check "noisy dispatch output stays out of the state" test -n "$ours" -a -z "${ours//[0-9]/}"
reset
export FAKE_DUP_DISPATCH=php-build.yml
must_pass "two runs with one request id" php 8.5 --build-only
assert_contains "the second one is reported" "$OUT" 'more than one php-build.yml run carries request'
assert_equals "the oldest is used" "$(jstate php-8.5 .build_run_id)" 1001

# --- PHP lines are checked before any dispatch, and each line keeps its own
# state.
reset
must_refuse "a CI-only line is refused" 'PHP 7.4 cannot be released' php 7.4
must_refuse "an unknown line is refused" 'PHP 9.9 cannot be released' php 9.9
must_refuse "a malformed line is refused" 'not a PHP line: 8' php 8
must_refuse "a line is required" 'usage: ./release.sh php <line>' php --build-only
assert_absent "nothing was dispatched" "$(gh_log)" 'workflow run'
must_pass "php 8.4 builds" php 8.4 --build-only
must_pass "php 8.5 builds beside it" php 8.5 --build-only
assert_equals "each line has its own state and tag" \
  "$(jstate php-8.4 .tag) $(jstate php-8.5 .tag)" "$PHP84_TAG $PHP_TAG"
assert_contains "8.4 was built alone" "$(gh_log)" '-f lines=8.4 -f oses=linux -f'
assert_contains "8.5 was built alone" "$(gh_log)" '-f lines=8.5 -f oses=linux -f'
plant_key
must_pass "php 8.5 publishes while 8.4 waits" php 8.5
assert_equals "8.4 still waits at its candidate" "$(jstate php-8.4 .phase)" candidate-ready
assert_contains "the push warning names the unpublished line" "$OUT" \
  'Warning: job php-8.4 (phase candidate-ready) is not published yet'

# --- A dirty checkout, a checkout behind main's head, and a candidate older
# than seven days.
reset
export FAKE_GIT_STATUS='?? junk'
must_refuse "a dirty checkout is refused" 'the checkout has local changes' php 8.5
unset FAKE_GIT_STATUS
export FAKE_LOCAL_HEAD=$HEAD_B
must_refuse "a checkout not at main's head is refused" "the checkout is at $HEAD_B, not main's head $HEAD_A" php 8.5
unset FAKE_LOCAL_HEAD
assert_absent "neither dispatched anything" "$(gh_log)" 'workflow run'
reset
export FAKE_CREATED_AT=2020-01-01T00:00:00Z
must_refuse "a candidate older than seven days is not published" 'more than 7 days ago' php 8.5
assert_equals "its age comes from the build run" "$(jstate php-8.5 .build_created_at)" 2020-01-01T00:00:00Z
assert_absent "no publish is dispatched" "$(gh_log)" 'php-publish.yml'

# --- Up-front refusals: a required reviewer, an existing release.
reset
export GH_ENV_JSON='{"name":"release","protection_rules":[{"type":"required_reviewers","reviewers":[{"type":"User"}]}]}'
must_refuse "a required reviewer is refused before the build" 'still requires approval' php 8.5
unset GH_ENV_JSON
jq --arg tag "$PHP_TAG" '. + [{id: 3, tag_name: $tag, name: "x", draft: false}]' "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
must_refuse "an existing release of the tag is refused" "a release or draft for $PHP_TAG already exists" php 8.5
assert_absent "neither dispatched anything" "$(gh_log)" 'workflow run'
reset
export FAKE_EXTRA_FOLDER=1
must_refuse "a candidate with a second folder is refused" 'must hold exactly one folder' php 8.5 --build-only

# --- Release notes are required before any dispatch.
reset
rm "$repo/catalog/notes/$PHP_TAG.txt"
must_refuse "a missing notes file is refused" "no release notes for $PHP_TAG" php 8.5
reset
export FAKE_NOTES_BAD=1
must_refuse "notes that fail the check are refused" 'do not pass ck-release notes check' php 8.5
assert_absent "neither dispatched anything" "$(gh_log)" 'workflow run'

# --- The head rules. Before the publish, a moved main is refused with
# --restart; after it, the catalog re-pins to the new head.
reset
must_pass "a build-only candidate" php 8.5 --build-only
export FAKE_HEAD=$HEAD_B
must_refuse "a moved main before the publish is refused" '--restart' php 8.5
assert_absent "no publish at the moved head" "$(gh_log)" 'php-publish.yml'
must_pass "--restart starts over at the new head" php 8.5 --restart --build-only
assert_equals "the new build is pinned to the new head" "$(jstate php-8.5 .build_commit)" "$HEAD_B"
check "the old state is archived" exists_glob "$state/jobs/archive/php-8.5-*.json"
reset
plant_key
must_pass "a build-only candidate" php 8.5 --build-only
export FAKE_GIT_STATUS=' M README.md'
must_refuse "the catalog phase needs a clean checkout" 'the checkout has local changes' php 8.5
assert_equals "the release is published" "$(jstate php-8.5 .phase)" published
unset FAKE_GIT_STATUS
export FAKE_HEAD=$HEAD_B
must_pass "a moved main does not strand a published release" php 8.5
assert_equals "the catalog phase is pinned to the new head" "$(jstate php-8.5 .catalog_commit)" "$HEAD_B"
assert_equals "the release was published once" "$(log_count 'workflow run php-publish.yml')" 1

# --- Failed runs, --retry and --restart.
reset
export FAKE_FAIL_WORKFLOWS=php-build.yml
must_refuse "a failed build at the same head needs --retry" '--retry' php 8.5
assert_equals "the job records the failed build" "$(jstate php-8.5 .phase)" build-failed
first=$(jstate php-8.5 .build_nonce)
unset FAKE_FAIL_WORKFLOWS
must_refuse "--retry is refused where nothing failed" '--retry applies only after a failed' nginx --retry
must_pass "--retry builds again at the same commit" php 8.5 --retry --build-only
assert_equals "two builds, two request ids" \
  "$(log_count 'workflow run php-build.yml') $([[ $(jstate php-8.5 .build_nonce) != "$first" ]] && echo new)" '2 new'
reset
export FAKE_FAIL_WORKFLOWS=php-build.yml
run_release php 8.5
unset FAKE_FAIL_WORKFLOWS
export FAKE_HEAD=$HEAD_B
must_pass "a failed build at a moved head starts fresh" php 8.5 --build-only
assert_contains "the fresh start is noted" "$OUT" 'starting fresh'
assert_equals "the fresh build is at the new head" "$(jstate php-8.5 .build_commit)" "$HEAD_B"

reset
plant_key
export FAKE_FAIL_WORKFLOWS=php-publish.yml
must_refuse "a failed publish that published nothing names --retry" 'nothing was published' php 8.5
must_refuse "the same command says the same" 'publish the same candidate again (no rebuild)' php 8.5
unset FAKE_FAIL_WORKFLOWS
must_pass "--retry publishes the same candidate and finishes" php 8.5 --retry
assert_equals "one build, two publishes of it" \
  "$(log_count 'workflow run php-build.yml') $(log_count "-f run_id=$(jstate php-8.5 .build_run_id) -f commit=$HEAD_A")" '1 2'
assert_contains "green banner" "$OUT" 'CATALOG CHECK GREEN.'

reset
export FAKE_FAIL_WORKFLOWS=php-publish.yml FAKE_PUBLISH_DRAFT=1
must_refuse "a failed publish that left a draft names it" 'left a draft' php 8.5
must_refuse "--retry is refused while the draft is there" 'a draft is left' php 8.5 --retry
must_refuse "--restart is refused while the draft is there" 'a draft for' php 8.5 --restart

# A publish dispatched just as main moved runs at the new head (where the
# workflow refuses it): the job names --restart, and --restart works once
# that run is over.
reset
must_pass "a build-only candidate" php 8.5 --build-only
export FAKE_DISPATCH_AT="php-publish.yml=$HEAD_B" FAKE_FAIL_WORKFLOWS=php-publish.yml
must_refuse "a publish run at another commit is refused" "ran at $HEAD_B, not $HEAD_A" php 8.5
unset FAKE_DISPATCH_AT
export FAKE_HEAD=$HEAD_B
must_refuse "--restart waits while that run is in flight" 'is in flight; --restart is refused' php 8.5 --restart
must_pass "--restart starts over once that run is over" php 8.5 --restart --build-only
assert_equals "the new build is at the new head" "$(jstate php-8.5 .build_commit)" "$HEAD_B"

# A publish request that no run carries yet holds --restart for a while: its
# run may not be listed yet.
reset
must_pass "a build-only candidate" php 8.5 --build-only
jq --arg at "$(date +%s)" '.publish_nonce = "req-0123456789abcdef" | .publish_dispatched_at = $at' \
  "$state/jobs/php-8.5.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/php-8.5.json"
must_refuse "--restart waits for a fresh publish request's run" 'and no run carries it yet' php 8.5 --restart
jq '.publish_dispatched_at = "1"' "$state/jobs/php-8.5.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/php-8.5.json"
must_pass "--restart starts over once that time has passed" php 8.5 --restart --build-only
assert_equals "no publish was dispatched" "$(log_count 'workflow run php-publish.yml')" 0

reset
export FAKE_PENDING_WORKFLOWS=php-publish.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a wait that runs out says to run again" 'still running; run the same command again' php 8.5
must_refuse "--restart is refused while the publish runs" 'a publish run is in flight' php 8.5 --restart

reset
plant_key
export FAKE_FAIL_WORKFLOWS=catalog-check.yml
must_refuse "a failed catalog check names --retry" 're-sign --retry' re-sign
must_refuse "the same command does not dispatch it again" 're-sign --retry' re-sign
assert_equals "one check so far" "$(log_count 'workflow run catalog-check.yml')" 1
unset FAKE_FAIL_WORKFLOWS
must_pass "--retry dispatches a new check" re-sign --retry
assert_equals "two checks" "$(log_count 'workflow run catalog-check.yml')" 2

# --- A run reported at another commit is refused even with an empty
# conclusion.
reset
export FAKE_VIEW_SHA=$HEAD_B
must_refuse "an in-progress run with no conclusion at another commit is refused" \
  "is at $HEAD_B, not $HEAD_A" php 8.5 --build-only
assert_absent "no candidate is taken from it" "$(gh_log)" 'run download'

# --- One command per job at a time; another job is not held up by it.
reset
mkdir -p "$state/jobs"
exec 8>"$state/jobs/php-8.5.lock"
flock -n 8
must_refuse "a second command on the same job is refused" \
  'another ./release.sh is working on job php-8.5' php 8.5 --build-only
check "it touched no state" test ! -e "$state/jobs/php-8.5.json"
must_pass "another job runs meanwhile" nginx --build-only
exec 8>&-
must_pass "the job runs once the first command has ended" php 8.5 --build-only

# --- Two jobs never prepare or sign the catalog at once.
reset
must_refuse "php 8.5 waits for its sign" 'the catalog is not signed yet' php 8.5
must_refuse "nginx cannot prepare meanwhile" 'the catalog is busy: job php-8.5' nginx
assert_equals "nginx holds at its published release" "$(jstate nginx .phase)" published
plant_key
must_pass "php 8.5 finishes" php 8.5
must_pass "then nginx prepares on top of it" nginx
assert_equals "nginx's catalog holds both new releases at sequence 4" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "4 nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1,$PHP_TAG"

# Every gh call that could change a release, a tag or an asset: an api call
# with a field, a method or a body, or a release subcommand that writes.
write_calls() {
  grep -E '^api .*( -f | -F |--method|-X |--input|--field|--raw-field)|^release (upload|edit|delete|create)' \
    "$FAKE/gh.log.raw" || true
}

desktop_refuses() { # <label> <needle> [args...]: refused, not done, no hand-off
  local label=$1 needle=$2
  shift 2
  must_refuse "$label" "$needle" desktop "$@"
  assert_absent "$label: no hand-off" "$OUT" 'DRAFT READY'
  check "$label: the job is not done" test "$(jstate desktop .phase)" != 'done'
  assert_equals "$label: nothing written to GitHub" "$(write_calls)" ''
}

# --- Desktop in test mode builds, install-tests and downloads the deb, and
# makes no release call at all.
reset
must_pass "desktop test mode runs to the checked artifact" desktop
nonce=$(jstate desktop .build_nonce)
assert_contains "it dispatches release=false with its request" "$(gh_log)" \
  "workflow run desktop-build.yml -R ckm-php/ckm-dev --ref main -f release=false -f request=$nonce"
assert_contains "it says nothing was drafted" "$OUT" 'DESKTOP BUILD GREEN (test mode: nothing was drafted or published)'
deb_sha=$(printf 'fake deb %s\n' "$FAKE_APP_VERSION" | sha256sum | cut -d' ' -f1)
assert_equals "it records the artifact's hash" "$(jstate desktop .deb_file) $(jstate desktop .deb_sha256)" "$APP_DEB $deb_sha"
assert_contains "the summary names the hash" "$OUT" "SHA256:   $deb_sha"
assert_contains "the version comes from Cargo.toml" "$OUT" "To build and draft v$FAKE_APP_VERSION for release"
assert_equals "the job is done at v0.3.0" "$(jstate desktop .phase) $(jstate desktop .app_tag)" "done v$FAKE_APP_VERSION"
assert_absent "test mode makes no release call" "$(cat "$FAKE/gh.log.raw")" 'releases'
assert_absent "test mode verifies no attestation" "$(gh_log)" 'attest'
assert_absent "test mode reads no MIN_SEQUENCE" "$OUT" 'MIN_SEQUENCE'
must_pass "the same command repeats the summary" desktop
assert_equals "without a second build" "$(log_count 'workflow run desktop-build.yml')" 1
reset
export FAKE_FAIL_WORKFLOWS=desktop-build.yml FAKE_DESKTOP_INSTALL=failure
desktop_refuses "a failed install test refuses" 'Install test (ubuntu:24.04 container and runner): failure'
assert_equals "the failed build is recorded" "$(jstate desktop .phase)" build-failed
assert_absent "no artifact is taken from it" "$(gh_log)" 'run download'
unset FAKE_FAIL_WORKFLOWS FAKE_DESKTOP_INSTALL
must_pass "--retry builds again" desktop --retry
assert_equals "two desktop builds" "$(log_count 'workflow run desktop-build.yml')" 2
reset
export FAKE_DESKTOP_INSTALL=skipped
desktop_refuses "a skipped install test refuses even in a green run" 'its jobs are not what this job needs'
assert_absent "nothing is downloaded" "$(gh_log)" 'run download'
reset
export FAKE_DESKTOP_DRAFT_JOB=success
desktop_refuses "a draft job that ran in test mode refuses" 'the draft job must be skipped'
reset
export FAKE_ARTIFACT_EXTRA=1
desktop_refuses "an artifact with a second file refuses" "must hold exactly $APP_DEB"

# --- Desktop --release checks the draft it made, file by file, and never
# publishes, edits, deletes or uploads.
reset
export FAKE_DRAFT_DECOY=1
# The warning case pins its own floor, below the fixture catalog's sequence,
# so it does not depend on the value the real trust.rs ships.
sed -i -E 's/^pub const MIN_SEQUENCE: u64 = [0-9]+;$/pub const MIN_SEQUENCE: u64 = 0;/' \
  "$repo/crates/ck-core/src/catalog/trust.rs"
must_pass "desktop --release runs to the checked draft" desktop --release
nonce=$(jstate desktop .build_nonce)
assert_contains "it dispatches release=true with its request" "$(gh_log)" \
  "workflow run desktop-build.yml -R ckm-php/ckm-dev --ref main -f release=true -f request=$nonce"
assert_contains "the hand-off says it is not published" "$OUT" "DRAFT READY, NOT PUBLISHED: v$FAKE_APP_VERSION"
draft_id=$(jq -r --arg m "ck-dev-app-release:$(jstate desktop .build_run_id)/1:" \
  '.[] | select((.body // "") | contains($m)) | .id' "$FAKE/releases.json")
assert_equals "the draft is found by this run's marker, not the decoy of its tag" "$(jstate desktop .draft_id)" "$draft_id"
assert_contains "it prints the draft's address" "$OUT" 'https://github.com/ckm-php/ckm-dev/releases/tag/untagged-0123abcd'
assert_contains "it prints the hash" "$OUT" "SHA256:   $deb_sha"
assert_contains "it names the owner's steps" "$OUT" 'Click "Publish release".'
assert_equals "both assets are downloaded by id" "$(log_count 'api asset ')" 2
assert_contains "the draft's deb attests against desktop-build" "$(gh_log)" \
  "attest $APP_DEB ckm-php/ckm-dev/.github/workflows/desktop-build.yml refs/heads/main"
assert_contains "MIN_SEQUENCE below the committed sequence is a warning" "$OUT" \
  "MIN_SEQUENCE is 0, below the committed catalog's sequence 2"
assert_equals "nothing written to GitHub" "$(write_calls)" ''
assert_absent "no git writes" "$(gh_log)" 'FORBIDDEN'
assert_contains "it says to rerun before publishing" "$OUT" \
  'Right before publishing, run ./release.sh desktop --release again'
must_pass "a rerun of the finished job" desktop --release
assert_equals "checks the draft again, without a second build" \
  "$(log_count 'api asset ') $(log_count 'workflow run desktop-build.yml')" '4 1'
deb_asset=$(jq -r --argjson id "$(jstate desktop .draft_id)" --arg deb "$APP_DEB" \
  '.[] | select(.id == $id) | .assets[] | select(.name == $deb) | .id' "$FAKE/releases.json")
printf 'swapped\n' >"$FAKE/assets/$deb_asset"
must_refuse "a draft deb swapped since is refused at the rerun" 'does not match its bytes' desktop --release
assert_absent "with no hand-off" "$OUT" 'DRAFT READY'
reset
sed -i -E 's/^pub const MIN_SEQUENCE: u64 = [0-9]+;$/pub const MIN_SEQUENCE: u64 = 2;/' \
  "$repo/crates/ck-core/src/catalog/trust.rs"
must_pass "desktop --release with MIN_SEQUENCE at the catalog's sequence" desktop --release
assert_absent "gives no warning" "$OUT" 'MIN_SEQUENCE'
reset
printf '%s\n' "$HEAD_A" >"$FAKE/tags/v$FAKE_APP_VERSION"
desktop_refuses "an existing tag refuses" "a tag v$FAKE_APP_VERSION already exists" --release
assert_absent "before any dispatch" "$(gh_log)" 'workflow run'
reset
jq --arg name "CK Dev $FAKE_APP_VERSION" '. + [{id: 9, tag_name: "untagged-99", name: $name, draft: true}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
desktop_refuses "a leftover draft of the title refuses" "a release or draft for v$FAKE_APP_VERSION already exists" --release
assert_absent "before any dispatch" "$(gh_log)" 'workflow run'
reset
export FAKE_DESKTOP_DRAFT_JOB=skipped
desktop_refuses "a skipped draft job refuses" 'the draft job must be success' --release
for broken in \
  'FAKE_DRAFT_NOT_DRAFT:is not a draft' \
  'FAKE_DRAFT_EXTRA_ASSET:must hold exactly two assets' \
  'FAKE_DRAFT_BAD_SUMS:SHA256SUMS on draft' \
  'FAKE_DRAFT_OTHER_DEB:differs from the build artifact' \
  'FAKE_ATTEST_FAIL:does not verify against desktop-build.yml'; do
  reset
  export "${broken%%:*}=1"
  desktop_refuses "${broken%%:*} refuses" "${broken#*:}" --release
  assert_equals "${broken%%:*}: the job holds at the draft check" "$(jstate desktop .phase)" built
done
reset
export FAKE_FAIL_WORKFLOWS=desktop-build.yml FAKE_DESKTOP_DRAFT_JOB=failure
desktop_refuses "a failed draft job names the leftover draft" 'delete it by hand' --release
jq --arg name "CK Dev $FAKE_APP_VERSION" '. + [{id: 9, tag_name: "untagged-99", name: $name, draft: true}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
unset FAKE_FAIL_WORKFLOWS FAKE_DESKTOP_DRAFT_JOB
desktop_refuses "--retry is refused while a draft is left" "a release or draft for v$FAKE_APP_VERSION already exists" --release --retry
assert_equals "one desktop build" "$(log_count 'workflow run desktop-build.yml')" 1
reset
must_pass "a test-mode build" desktop
must_pass "a --release job at the same head starts afresh" desktop --release
assert_contains "the test-mode state is archived" "$OUT" 'the last desktop job (./release.sh desktop) is complete'
assert_equals "it built again, in release mode" "$(log_count '-f release=true')" 1
reset
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a desktop build still running says to run again" 'still running; run the same command again' desktop
must_refuse "--release does not take over a test-mode build" 'the desktop job was started as ./release.sh desktop' desktop --release
must_refuse "--restart is refused while the build runs" 'is in flight; --restart is refused' desktop --release --restart

# --- A runtime job and desktop never block each other.
reset
must_refuse "php 8.5 waits for its sign, holding the catalog" 'the catalog is not signed yet' php 8.5
must_pass "desktop builds meanwhile" desktop
assert_equals "php 8.5 still waits at its sign" "$(jstate php-8.5 .phase)" catalog-prepared
assert_equals "the catalog is still php 8.5's" "$(cat "$state/catalog.owner")" php-8.5
reset
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a desktop build in flight" 'still running' desktop
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
plant_key
must_pass "nginx releases while desktop builds" nginx
assert_absent "the push warning leaves desktop out" "$OUT" 'Warning: job desktop'
must_pass "then desktop finishes" desktop
assert_equals "one desktop build" "$(log_count 'workflow run desktop-build.yml')" 1

# --- Withdraw and restore sign the next sequence over the set minus or plus
# one version, never building, publishing or touching a release.
reset
must_refuse "the last PHP of a line needs --last" 'is the last PHP 8.5 version' withdraw php 8.5.13-ck1
must_refuse "a version that is not listed" 'is not in the published catalog' withdraw php 8.5.99-ck1
must_refuse "a malformed version" 'not a php release version: 8.5' withdraw php 8.5
must_refuse "an unknown name" 'not a runtime name: node' withdraw node 1.0.0-ck1
must_refuse "--last is for withdraw" '--last is for withdraw' restore php 8.5.13-ck1 --last
must_refuse "restoring a listed version" 'is in the published catalog already' restore php 8.5.13-ck1
must_refuse "restoring a version with no release" 'has no published release' restore php 8.5.99-ck1
printf '{"version":3,"job":"php-8.5","kind":"php","line":"8.5","tag":"%s","phase":"published"}\n' "$PHP_TAG" \
  >"$state/jobs/php-8.5.json"
must_refuse "restoring a release a runtime job still holds" "job php-8.5 is still releasing $PHP_TAG" restore php "${PHP_TAG#php-}"
rm "$state/jobs/php-8.5.json"
assert_absent "none dispatched anything" "$(gh_log)" 'workflow run'
# A catalog with two PHP 8.5 builds, both published.
jq --arg tag "$PHP_TAG" '. + [{id: 3, tag_name: $tag, name: "PHP 8.5.14-ck1", draft: false}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/$PHP_TAG"
jq --argjson entry "$(fake_entry "$PHP_TAG")" '.runtimes += [$entry]' \
  "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
publish_payload
plant_key
: >"$FAKE/gh.log.raw"
must_pass "withdraw php 8.5.13-ck1 signs the set without it" withdraw php 8.5.13-ck1
assert_equals "the next sequence, minus that version" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" "3 nginx-1.30.8-ck1,$PHP_TAG"
assert_contains "the commit hint names the withdraw" "$OUT" 'catalog sequence 3 (withdraw php 8.5.13-ck1)'
assert_contains "it says the release stays" "$OUT" 'Its release, tag and attestation stay (D25)'
assert_equals "it dispatches only the catalog check" \
  "$(grep '^workflow run' "$FAKE/gh.log" | grep -vc 'catalog-check.yml' || true)" 0
assert_absent "the withdrawn release is not even downloaded" "$(gh_log)" 'release download php-8.5.13-ck1'
assert_equals "its only write is the catalog upload" "$(write_calls)" \
  'release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev --clobber'
check "its release and tag stay" test -f "$FAKE/tags/php-8.5.13-ck1" -a \
  "$(jq '[.[] | select(.tag_name == "php-8.5.13-ck1")] | length' "$FAKE/releases.json")" = 1
export FAKE_HEAD=$HEAD_B
must_pass "status reads a finished catalog-op" status
must_pass "restore php 8.5.13-ck1 puts it back" restore php 8.5.13-ck1
assert_equals "the next sequence, plus that version" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "4 nginx-1.30.8-ck1,php-8.5.13-ck1,$PHP_TAG"
assert_contains "the restored release attests against php-publish" "$(gh_log)" \
  'attest php-8.5.13-ck1-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/php-publish.yml'
assert_contains "the commit hint names the restore" "$OUT" 'catalog sequence 4 (restore php 8.5.13-ck1)'
export FAKE_HEAD=$HEAD_C
must_refuse "the last nginx needs --last" 'is the last nginx version' withdraw nginx 1.30.8-ck1
must_pass "a refused operation does not block another" withdraw php 8.5.13-ck1 --last
assert_contains "it archives the refused one" "$OUT" 'stopped at its up-front checks'
assert_equals "a withdraw that was not the last" "$(payload_runtimes)" "nginx-1.30.8-ck1,$PHP_TAG"
export FAKE_HEAD=$HEAD_A
must_pass "with --last the last nginx goes" withdraw nginx 1.30.8-ck1 --last
assert_equals "the set holds no nginx" "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" "6 $PHP_TAG"
assert_equals "the state records --last" "$(jstate catalog-op .last)" true

# --- --last given at a resumed withdraw counts, not only the stored one.
reset
plant_key
export FAKE_ATTEST_FAIL=1
must_refuse "a withdraw stopped at its prepare" 'does not verify against nginx-publish.yml' \
  withdraw php 8.5.13-ck1 --last
unset FAKE_ATTEST_FAIL
jq '.last = "false"' "$state/jobs/catalog-op.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/catalog-op.json"
must_refuse "without the flag the last PHP 8.5 stays" 'is the last PHP 8.5 version' withdraw php 8.5.13-ck1
must_pass "--last given now withdraws it" withdraw php 8.5.13-ck1 --last
assert_equals "and is stored" "$(jstate catalog-op .last) $(payload_runtimes)" 'true nginx-1.30.8-ck1'

# --- A withdraw counts each active platform: the last PHP 8.5 that carries
# macOS goes only with --last, even with a Linux-only 8.5 left.
reset
plant_key
set_active '["linux","macos"]'
jq --arg tag "$PHP_TAG" '. + [{id: 3, tag_name: $tag, name: "PHP 8.5.14-ck1", draft: false}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/$PHP_TAG"
printf 'linux-x86_64\n' >"$FAKE/platforms/$PHP_TAG"
jq --argjson entry "$(fake_entry "$PHP_TAG")" '.runtimes += [$entry]' \
  "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
publish_payload
must_refuse "the last PHP 8.5 for macOS needs --last" \
  'withdrawing php-8.5.13-ck1 leaves no PHP 8.5 version for macos-aarch64' withdraw php 8.5.13-ck1
must_pass "with --last it goes" withdraw php 8.5.13-ck1 --last
assert_equals "the Linux-only 8.5 stays" "$(payload_runtimes)" "nginx-1.30.8-ck1,$PHP_TAG"
# A runtime with no active platform at all (MySQL while only macOS is on)
# has no platform to count, so the switch is no reason to refuse.
reset
plant_key
set_active '["macos"]'
for t in mysql-8.4.13.1-ck1 "$MYSQL_TAG"; do
  jq --arg tag "$t" '. + [{id: (length + 10), tag_name: $tag, name: "MySQL \($tag)", draft: false}]' \
    "$FAKE/releases.json" >"$FAKE/r.json"
  mv "$FAKE/r.json" "$FAKE/releases.json"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/$t"
  jq --argjson entry "$(fake_entry "$t")" '.runtimes += [$entry]' \
    "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
  mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
done
publish_payload
must_pass "a MySQL with no active platform is withdrawn without --last" withdraw mysql 8.4.13.1-ck1
assert_equals "the other MySQL stays" "$(payload_runtimes)" "$MYSQL_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"

# --- A restore brings back only what a signed catalog committed on main
# listed, and only as it was listed.
reset
plant_key
jq '. + [{id: 3, tag_name: "php-8.5.99-ck1", name: "PHP 8.5.99-ck1", draft: false}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/php-8.5.99-ck1"
# A committed envelope lists it, but its signature does not verify.
jq -n --argjson php "$(fake_entry php-8.5.99-ck1)" \
  '{schema: 1, sequence: 1, expires: "2027-01-01T00:00:00Z", runtimes: [$php]}' >"$work/forged.json"
jq -n --arg payload "$(jq -r -Rs @base64 <"$work/forged.json")" \
  '{format: 1, key_id: "selftest", payload: $payload, signature: "forged"}' >"$work/forged-envelope.json"
commit_history "$work/forged-envelope.json" >/dev/null
must_refuse "a tag no signed catalog listed is not restored" \
  'php-8.5.99-ck1 was never listed by a signed catalog committed on main' restore php 8.5.99-ck1
export FAKE_GIT_LOG_FAIL=1
must_refuse "an unreadable history refuses the restore" 'cannot read the history of catalog/catalog-v1.json' \
  restore php 8.5.99-ck1
unset FAKE_GIT_LOG_FAIL
# A listing whose archives differ from what the release now rebuilds.
reset
plant_key
jq '.runtimes |= map(select(.name != "php"))' "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
history_first=$(tail -n 1 "$FAKE/history/order")
jq -j '.payload | @base64d' "$FAKE/history/$history_first.json" |
  jq '.runtimes |= map(if .name == "php" then .artifacts[0].sha256 = ("0" * 64) else . end)' >"$work/changed.json"
jq -n --arg payload "$(jq -r -Rs @base64 <"$work/changed.json")" \
  '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' >"$FAKE/history/$history_first.json"
publish_payload
must_refuse "a restore whose rebuilt entry differs from the listed one is refused" \
  'the rebuilt php-8.5.13-ck1 differs from the entry a signed catalog listed' restore php 8.5.13-ck1
assert_contains "the refusal says how to start over" "$OUT" 'run ./release.sh restore php 8.5.13-ck1 --restart'
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0
# The same with only an archive's size changed.
reset
plant_key
jq '.runtimes |= map(select(.name != "php"))' "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
history_first=$(tail -n 1 "$FAKE/history/order")
jq -j '.payload | @base64d' "$FAKE/history/$history_first.json" |
  jq '.runtimes |= map(if .name == "php" then .artifacts[0].size += 1 else . end)' >"$work/changed.json"
jq -n --arg payload "$(jq -r -Rs @base64 <"$work/changed.json")" \
  '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' >"$FAKE/history/$history_first.json"
publish_payload
must_refuse "a restore whose listed archive size differs is refused" \
  'the rebuilt php-8.5.13-ck1 differs from the entry a signed catalog listed' restore php 8.5.13-ck1

# --- Status: every job's phase and next action, and the marker; it reads
# only, and creates nothing.
reset
must_refuse "php 8.5 waits for its sign" 'the catalog is not signed yet' php 8.5
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "desktop still building" 'still running' desktop
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
before=$(wc -l <"$FAKE/gh.log.raw")
listing=$(find "$state" | LC_ALL=C sort)
must_pass "status reads every job" status
assert_contains "it names the php job and its sign" "$OUT" 'php-8.5: catalog-prepared (./release.sh php 8.5,'
assert_contains "with the sign as its next action" "$OUT" 'next: sign catalog/payload-v1.json (sequence 3)'
assert_contains "it names the desktop build" "$OUT" \
  "desktop: build-dispatched (./release.sh desktop, updated"
assert_contains "and how to resume it" "$OUT" \
  "next: run ./release.sh desktop to wait for build run $(jstate desktop .build_run_id)"
assert_contains "it names the marker's owner" "$OUT" 'Catalog marker: held by php-8.5'
assert_equals "status calls no gh" "$(wc -l <"$FAKE/gh.log.raw")" "$before"
assert_equals "status writes nothing" "$(find "$state" | LC_ALL=C sort)" "$listing"
OUT=$(CK_RELEASE_STATE_DIR="$work/none" bash "$repo/release.sh" status 2>&1) && STATUS=0 || STATUS=$?
assert_equals "status with no state succeeds" "$STATUS" 0
assert_contains "and says so" "$OUT" 'no jobs'
check "without creating the state folder" test ! -e "$work/none"

if [[ $fail_count != 0 ]]; then
  printf 'release-selftest: %s check(s) failed, %s passed\n' "$fail_count" "$ok_count" >&2
  exit 1
fi
printf 'release-selftest: %s checks passed\n' "$ok_count"
