#!/usr/bin/env bash
# The release command's self-test. It copies release.sh into a sandbox
# checkout and drives it against a fake GitHub (gh), git, cargo and
# ck-release: no network, no dispatch, no key and no real repository. The
# command `cd`s to its own folder, so only the sandbox copy ever runs.
#
# The fake gh keeps runs and releases in files, takes the run title from the
# dispatched `request`, and logs every call, so the test asserts both the
# flow (what was dispatched, with which arguments) and the refusals. The fake
# git runs only inside the sandbox checkout and allows exactly the catalog
# commit (with RELEASES.md), the app's version commit and their fast-forward
# push; every other write is logged and fails the test. The fake CI run sits
# on the nearest commit below main's head that changed more than the paths
# ci.yml ignores, as GitHub's path filter leaves it. GIT_DIR points at nothing, so even a real git could not find a
# repository.
set -euo pipefail

TESTS_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO_ROOT=$(cd "$TESTS_DIR/../.." && pwd -P)

work=$(mktemp -d "${TMPDIR:-/tmp}/ck-release-selftest.XXXXXXXX")
# Physical, as release.sh sees its own folder: the fake git compares it.
work=$(cd "$work" && pwd -P)
case $work in
  "$REPO_ROOT" | "$REPO_ROOT"/*)
    printf 'release-selftest: the sandbox %s must be outside the repository\n' "$work" >&2
    rm -rf -- "$work"
    exit 1
    ;;
esac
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
PHP82_TAG='php-8.2.30-ck1'
NGINX_TAG='nginx-1.31.0-ck1'
MYSQL_TAG='mysql-8.4.14.1-ck1'
VALKEY_TAG='valkey-9.2.3-ck1'
MAILPIT_TAG='mailpit-1.35.2-ck1'
COMPOSER_TAG='composer-2.11.5-ck1'
PHPMYADMIN_TAG='phpmyadmin-5.2.4-ck1'
ADMINER_TAG='adminer-6.3.4-20261231-01'
NODE16_TAG='node-16.20.3-20261231-01'
NODE22_TAG='node-22.24.1-20261231-01'
POSTGRESQL_TAG='postgresql-18.8-20261231-01'
HEAD_C=3333333333333333333333333333333333333333
FAKE_APP_VERSION='0.3.0'
APP_DEB="ck-dev_${FAKE_APP_VERSION}_amd64.deb"
# The draft title of that version, spelled out: it pins the plain form.
APP_TITLE='CK Dev 0.3.0'
FAKE_REPO=$repo
# Outside $FAKE, which every scenario wipes: any forbidden git call fails the
# whole run at the end.
FORBIDDEN_LOG="$work/forbidden.log"
: >"$FORBIDDEN_LOG"
export FAKE FAKE_REPO FORBIDDEN_LOG PHP_TAG NGINX_TAG MYSQL_TAG VALKEY_TAG MAILPIT_TAG COMPOSER_TAG PHPMYADMIN_TAG ADMINER_TAG \
  NODE16_TAG NODE22_TAG POSTGRESQL_TAG FAKE_APP_VERSION APP_TITLE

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
# The git writes the fake allowed, one argument list per line.
git_log() { cat "$FAKE/git.log"; }
git_count() { # <line prefix> -> how many allowed git writes start with it
  grep -c -- "^$1" "$FAKE/git.log" || true
}
forbidden() { cat "$FORBIDDEN_LOG"; }
# Main's head after the fake git's last push.
pushed() { cat "$FAKE/git/pushed"; }

# Main moves on GitHub (someone else's push), and the checkout follows it.
move_main() { # <commit>
  export FAKE_HEAD=$1
  rm -f -- "$FAKE/git/pushed" "$FAKE/git/local"
}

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

# Main's head: the fake git's last push, else the test's FAKE_HEAD.
main_sha() {
  if [[ -f $FAKE/git/pushed ]]; then
    cat "$FAKE/git/pushed"
  else
    printf '%s\n' "$FAKE_HEAD"
  fi
}

# The CI run's commit: FAKE_CI_AT, else the nearest commit from main's head
# down that changed anything but ci.yml's ignored paths. A commit with no
# record counts as code.
only_ignored() { # <files file>
  local name any=no
  while IFS= read -r name; do
    case $name in
      catalog/payload-v1.json | catalog/catalog-v1.json | RELEASES.md) any=yes ;;
      *) return 1 ;;
    esac
  done <"$1"
  [[ $any == yes ]]
}
ci_sha() {
  local c
  if [[ -n ${FAKE_CI_AT:-} ]]; then
    printf '%s\n' "$FAKE_CI_AT"
    return 0
  fi
  c=$(main_sha)
  while [[ -f $FAKE/git/$c.files && -f $FAKE/git/$c.parent ]] && only_ignored "$FAKE/git/$c.files"; do
    c=$(cat "$FAKE/git/$c.parent")
  done
  printf '%s\n' "$c"
}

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
    postgresql-build.yml) echo 'PostgreSQL build' ;;
    postgresql-publish.yml) echo 'PostgreSQL publish' ;;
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
    adminer) echo Adminer ;;
    node) echo Node.js ;;
    postgresql) echo PostgreSQL ;;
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

node_version() { # <major>
  case $1 in
    16) printf '%s\n' "${NODE16_TAG#node-}" ;;
    22) printf '%s\n' "${NODE22_TAG#node-}" ;;
    *) fail "no Node version for major ${1:-none}" ;;
  esac
}

# The platforms a tag's release holds: $FAKE/platforms/<tag> when the test
# wrote one (the old two-archive tags), else Linux for the Linux-only
# runtimes, else the new builds' set. Kept in step with tag_platforms in the
# test.
tag_platforms() { # <tag>
  if [[ -f $FAKE/platforms/$1 ]]; then
    cat "$FAKE/platforms/$1"
  elif [[ $1 =~ ^(mysql|valkey|mailpit|composer|phpmyadmin|adminer|node|postgresql)- ]]; then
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
    --argjson id "$id" --arg wf "$1" --arg title "$2" --arg head "$RUN_HEAD" \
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
      --argjson id "$decoy" --arg tag "v$version" --arg name "$APP_TITLE" --arg head "$head"
  fi
  id=$(next_id)
  update "$FAKE/releases.json" '. + [{id: $id, tag_name: $tag, name: $name,
      draft: ($published | not), target_commitish: $head,
      body: "CK Dev \($version) for Linux.\n\n<!-- ck-dev-app-release:\($run)/1:\($tag) -->\n",
      html_url: "https://github.com/ckm-php/ckm-dev/releases/tag/untagged-0123abcd", assets: $assets}]' \
    --argjson id "$id" --arg tag "v$version" --arg name "$APP_TITLE" --arg head "$head" \
    --arg version "$version" --arg run "$run_id" --argjson assets "$assets" \
    --argjson published "$([[ ${FAKE_DRAFT_NOT_DRAFT:-} == 1 ]] && echo true || echo false)"
  rm -rf "$dir"
}

# The owner's Publish click on the app draft <id>: its tag at the draft's
# commit (or FAKE_PUBLISH_TAG_AT), attested by the app's build, made the
# latest release unless FAKE_NOT_LATEST. FAKE_PUBLISHED_OTHER_DEB replaces
# the deb (and its SHA256SUMS, consistently) at the click.
publish_app() { # <id>
  local id=$1 rel tag head assets dir deb
  rel=$(jq -c --argjson id "$id" 'first(.[] | select(.id == $id))' "$FAKE/releases.json")
  tag="v$FAKE_APP_VERSION"
  head=$(jq -r .target_commitish <<<"$rel")
  assets=$(jq -c .assets <<<"$rel")
  if [[ ${FAKE_PUBLISHED_OTHER_DEB:-} == 1 ]]; then
    dir=$(mktemp -d "$FAKE/.swap.XXXXXX")
    deb="ck-dev_${FAKE_APP_VERSION}_amd64.deb"
    printf 'another deb\n' >"$dir/$deb"
    printf '%s  %s\n' "$(sha256sum <"$dir/$deb" | cut -d' ' -f1)" "$deb" >"$dir/SHA256SUMS"
    assets=$(jq -nc --argjson a "$(add_asset "$deb" "$dir/$deb")" --argjson b "$(add_asset SHA256SUMS "$dir/SHA256SUMS")" '[$a, $b]')
    rm -rf "$dir"
  fi
  update "$FAKE/releases.json" 'map(if .id == $id then .draft = false | .tag_name = $tag | .assets = $assets
      | .immutable = $immutable | .published_at = $at else . end)' \
    --argjson id "$id" --arg tag "$tag" --argjson assets "$assets" --arg at "$(now)" \
    --argjson immutable "$([[ ${FAKE_APP_MUTABLE:-} == 1 ]] && echo false || echo true)"
  printf '%s\n' "${FAKE_PUBLISH_TAG_AT:-$head}" >"$FAKE/tags/$tag"
  printf 'desktop-build.yml\n' >"$FAKE/signers/$tag"
  if [[ ${FAKE_NOT_LATEST:-} != 1 ]]; then
    printf '%s\n' "$tag" >"$FAKE/latest"
  fi
}

# Someone re-uploads the draft's deb with other bytes while it is a draft:
# new asset ids, digests that match the new bytes.
swap_draft_deb() { # <id>
  local id=$1 dir deb assets
  dir=$(mktemp -d "$FAKE/.swap.XXXXXX")
  deb="ck-dev_${FAKE_APP_VERSION}_amd64.deb"
  printf 'swapped deb\n' >"$dir/$deb"
  printf '%s  %s\n' "$(sha256sum <"$dir/$deb" | cut -d' ' -f1)" "$deb" >"$dir/SHA256SUMS"
  assets=$(jq -nc --argjson a "$(add_asset "$deb" "$dir/$deb")" --argjson b "$(add_asset SHA256SUMS "$dir/SHA256SUMS")" '[$a, $b]')
  rm -rf "$dir"
  update "$FAKE/releases.json" 'map(if .id == $id then .assets = $assets else . end)' \
    --argjson id "$id" --argjson assets "$assets"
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
    update "$FAKE/releases.json" '. + [{id: $id, tag_name: $tag, name: $name, draft: false, published_at: $at}]' \
      --argjson id "$id" --arg tag "$tag" --arg name "$title $version" --arg at "$(now)"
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
      repos/ckm-php/ckm-dev/commits/main) printf '{"sha":"%s"}\n' "$(main_sha)" ;;
      repos/ckm-php/ckm-dev/immutable-releases) printf '{"enabled":true}\n' ;;
      repos/ckm-php/ckm-dev/environments/release)
        default_env='{"name":"release","protection_rules":[{"type":"branch_policy"}]}'
        printf '%s\n' "${GH_ENV_JSON:-$default_env}"
        ;;
      # A published release always carries its publication time; the
      # fixtures written inline get a fixed one.
      'repos/ckm-php/ckm-dev/releases?per_page=100')
        jq 'map(if .draft then . else .published_at //= "2026-12-01T00:00:00Z" end)' "$FAKE/releases.json"
        ;;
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
      repos/ckm-php/ckm-dev/releases/latest)
        [[ -f $FAKE/latest ]] || fail 'HTTP 404: no latest release'
        printf '{"tag_name":"%s"}\n' "$(cat "$FAKE/latest")"
        ;;
      # One release by id. Each look at the app draft counts: after
      # FAKE_PUBLISH_AFTER_VIEWS looks the owner has clicked Publish, and
      # FAKE_DRAFT_SWAP_ON_VIEW swaps its deb at the first look.
      repos/ckm-php/ckm-dev/releases/[1-9]*)
        id=${path##*/}
        [[ $id =~ ^[1-9][0-9]*$ ]] || fail "unhandled api: $*"
        rel=$(jq -c --argjson id "$id" 'first(.[] | select(.id == $id)) // empty' "$FAKE/releases.json")
        [[ -n $rel ]] || fail "HTTP 404: no release $id"
        log "api release $id"
        if [[ $(jq -r .draft <<<"$rel") == true ]]; then
          views=0
          if [[ -f $FAKE/views-$id ]]; then
            views=$(cat "$FAKE/views-$id")
          fi
          views=$((views + 1))
          printf '%s\n' "$views" >"$FAKE/views-$id"
          if [[ ${FAKE_DRAFT_SWAP_ON_VIEW:-} == 1 && $views == 1 ]]; then
            swap_draft_deb "$id"
          fi
          if [[ -n ${FAKE_PUBLISH_AFTER_VIEWS:-} ]] && ((views >= FAKE_PUBLISH_AFTER_VIEWS)); then
            publish_app "$id"
          fi
          rel=$(jq -c --argjson id "$id" 'first(.[] | select(.id == $id))' "$FAKE/releases.json")
        fi
        printf '%s\n' "$rel"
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
      postgresql-build.yml) tag=$POSTGRESQL_TAG ;;
      repack-build.yml)
        name=$(fval name "$@") || fail 'repack-build.yml dispatched without a name'
        line=$(fval line "$@" || true)
        [[ $name == node || -z $line ]] || fail "repack-build.yml dispatched $name with a line"
        case $name in
          mailpit) tag=$MAILPIT_TAG ;;
          composer) tag=$COMPOSER_TAG ;;
          phpmyadmin) tag=$PHPMYADMIN_TAG ;;
          adminer) tag=$ADMINER_TAG ;;
          node) tag="node-$(node_version "$line")" ;;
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
          line=$(fval line "$@" || true)
          if [[ $name == node ]]; then
            major=${tag#node-}
            [[ $line == "${major%%.*}" ]] || fail "repack-publish.yml dispatched for node ${line:-with no line}, but build run $build made $tag"
          else
            [[ -z $line ]] || fail "repack-publish.yml dispatched $name with a line"
          fi
        elif fval name "$@" >/dev/null; then
          fail "$wf takes no name"
        fi
        ;;
    esac
    if [[ $wf == repack-* ]] && line=$(fval line "$@"); then
      title="$(title_of "$wf") $(fval name "$@") $line $request"
    elif [[ $wf == repack-* ]]; then
      title="$(title_of "$wf") $(fval name "$@") $request"
    else
      title="$(title_of "$wf") $request"
    fi
    RUN_HEAD=$(main_sha)
    if [[ ${FAKE_DISPATCH_AT:-} == "$wf="* ]]; then
      # main moved between the head check and the dispatch
      RUN_HEAD=${FAKE_DISPATCH_AT#*=}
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
      rerun)
        [[ $3 == 9000 && " $* " == *' --failed '* ]] || fail "unexpected re-run: $*"
        [[ -z ${FAKE_CI_RERUN_REFUSED:-} ]] || fail 'HTTP 403: cannot re-run'
        log "run rerun $3 --failed"
        printf '0\n' >"$FAKE/ci-rerun"
        ;;
      list)
        wf=$(opt --workflow "$@")
        if [[ $wf == ci.yml ]]; then
          # FAKE_CI_LATE: the push's CI run is listed only from that many
          # lists on; FAKE_CI_NONE: never.
          lists=0
          if [[ -f $FAKE/ci-lists ]]; then
            lists=$(cat "$FAKE/ci-lists")
          fi
          lists=$((lists + 1))
          printf '%s\n' "$lists" >"$FAKE/ci-lists"
          if [[ -n ${FAKE_CI_NONE:-} ]] || ((lists <= ${FAKE_CI_LATE:-0})); then
            printf '[]\n'
          else
            printf '[{"databaseId":9000,"headSha":"%s","createdAt":"%s"}]\n' "$(ci_sha)" "$(now)"
          fi
        else
          jq --arg wf "$wf" '[.[] | select(.workflow == $wf)
            | {databaseId, displayTitle, headSha, createdAt}] | reverse' "$FAKE/runs.json"
        fi
        ;;
      view)
        id=$3
        if [[ $id == 9000 ]]; then
          # A re-run is listed as attempt 1 for FAKE_CI_RERUN_LAG looks, then
          # as attempt 2, in progress once and then FAKE_CI_RERUN_CONCLUSION.
          attempt=1 status=completed conclusion=${FAKE_CI_CONCLUSION:-success}
          if [[ -f $FAKE/ci-rerun ]]; then
            looks=$(($(cat "$FAKE/ci-rerun") + 1))
            printf '%s\n' "$looks" >"$FAKE/ci-rerun"
            lag=${FAKE_CI_RERUN_LAG:-0}
            if ((looks > lag)); then
              attempt=2 conclusion=${FAKE_CI_RERUN_CONCLUSION:-$conclusion}
              if ((looks <= lag + 2)); then
                status=in_progress conclusion=''
              fi
            fi
          fi
          printf '{"status":"%s","conclusion":"%s","headSha":"%s","attempt":%s}\n' \
            "$status" "$conclusion" "$(ci_sha)" "$attempt"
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
          postgresql-build.yml) want='postgresql-release-set-1' ;;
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
        if [[ $tag == v[0-9]* ]]; then
          dest=$(opt -D "$@")
          mkdir -p "$dest"
          jq -r --arg tag "$tag" 'first(.[] | select(.tag_name == $tag and (.draft | not))) | .assets[]
            | "\(.id)\t\(.name)"' "$FAKE/releases.json" |
            while IFS=$'\t' read -r asset name; do
              cp "$FAKE/assets/$asset" "$dest/$name"
            done
          exit 0
        fi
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
# Fake git: the reads release.sh makes, and exactly three writes, matched
# on their whole argument lists: the commit of the two catalog files (and
# RELEASES.md) with the fixed message, the app's version commit of its three
# version files, and the fast-forward push of the checkout's commit to main.
# Anything else is logged as forbidden and refused. A diff must list a
# rename's two paths (--no-renames). It runs only inside the sandbox checkout.
# Its state is in $FAKE/git: each commit's parent and files, the checkout's
# head (local) and main's head after a push (pushed). The committed version
# files are in $FAKE/tree.
set -u
forbid() {
  printf 'FORBIDDEN git %s (in %s)\n' "$*" "$PWD" >>"$FORBIDDEN_LOG"
  exit 99
}
case $PWD in
  "$FAKE_REPO" | "$FAKE_REPO"/*) ;;
  *) forbid "$@" ;;
esac
main_sha() {
  if [[ -f $FAKE/git/pushed ]]; then
    cat "$FAKE/git/pushed"
  else
    printf '%s\n' "$FAKE_HEAD"
  fi
}
local_sha() {
  if [[ -n ${FAKE_LOCAL_HEAD:-} ]]; then
    printf '%s\n' "$FAKE_LOCAL_HEAD"
  elif [[ -f $FAKE/git/local ]]; then
    cat "$FAKE/git/local"
  else
    printf '%s\n' "$FAKE_HEAD"
  fi
}
# The two catalog files that differ from their committed copies, sorted.
catalog_changes() {
  cmp -s "$FAKE_REPO/catalog/catalog-v1.json" "$FAKE/committed.json" || printf 'catalog/catalog-v1.json\n'
  cmp -s "$FAKE_REPO/catalog/payload-v1.json" "$FAKE/committed-payload.json" || printf 'catalog/payload-v1.json\n'
}
VERSION_FILES='Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs'
# The version files that differ from their committed copies, sorted.
version_changes() {
  local f
  for f in $VERSION_FILES; do
    cmp -s "$FAKE_REPO/$f" "$FAKE/tree/$f" || printf '%s\n' "$f"
  done
}
message_re='^chore\(catalog\): catalog sequence [1-9][0-9]* \(.+\)$'
version_message_re='^App version (0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
# A new commit on top of the checkout's head, holding <files>.
new_commit() { # <files, one per line>
  local parent n sha
  parent=$(local_sha)
  n=$(($(cat "$FAKE/git/count") + 1))
  printf '%s\n' "$n" >"$FAKE/git/count"
  sha=$(printf 'c0ffee%034x' "$n")
  printf '%s\n' "$parent" >"$FAKE/git/$sha.parent"
  printf '%s\n' "$1" >"$FAKE/git/$sha.files"
  printf '%s\n' "$sha" >"$FAKE/git/local"
  printf '%s\n' "$sha"
}
case "$#:$*" in
  '2:status --porcelain')
    catalog_changes | sed 's/^/ M /'
    version_changes | sed 's/^/ M /'
    cmp -s "$FAKE_REPO/RELEASES.md" "$FAKE/tree/RELEASES.md" || printf ' M RELEASES.md\n'
    if [[ -n ${FAKE_GIT_STATUS:-} ]]; then
      printf '%s\n' "$FAKE_GIT_STATUS"
    fi
    ;;
  '2:rev-parse HEAD') local_sha ;;
  '2:rev-parse HEAD~1')
    sha=$(local_sha)
    [[ -f $FAKE/git/$sha.parent ]] || exit 128
    cat "$FAKE/git/$sha.parent"
    ;;
  '2:rev-parse '*'~1')
    sha=${2%~1}
    [[ $sha =~ ^[0-9a-f]{40}$ ]] || forbid "$@"
    [[ -f $FAKE/git/$sha.parent ]] || exit 128
    cat "$FAKE/git/$sha.parent"
    ;;
  '5:diff --no-renames --name-only '*)
    if [[ $4 == HEAD~1 && $5 == HEAD ]]; then
      sha=$(local_sha)
    elif [[ $5 =~ ^[0-9a-f]{40}$ && $4 == "$5~1" ]]; then
      sha=$5
    else
      forbid "$@"
    fi
    [[ -f $FAKE/git/$sha.files ]] || exit 128
    cat "$FAKE/git/$sha.files"
    ;;
  '4:symbolic-ref -q --short HEAD')
    [[ -z ${FAKE_GIT_DETACHED:-} ]] || exit 1
    printf '%s\n' "${FAKE_GIT_BRANCH:-main}"
    ;;
  # Remi's security branch, read-only: FAKE_REMI_HEADS holds
  # <line>=<head> pairs, and FAKE_REMI_FAIL makes the read fail.
  '4:ls-remote --heads https://github.com/remicollet/php-src-security refs/heads/PHP-'*'-security-backports')
    [[ ${GIT_CONFIG_GLOBAL:-} == /dev/null && -n ${GIT_CONFIG_NOSYSTEM:-} ]] || forbid "$@"
    printf '%s\n' "$4" >>"$FAKE/ls-remote.log"
    [[ -z ${FAKE_REMI_FAIL:-} ]] || exit 128
    line=${4#refs/heads/PHP-}
    line=${line%-security-backports}
    for pair in ${FAKE_REMI_HEADS:-}; do
      if [[ ${pair%%=*} == "$line" ]]; then
        printf '%s\t%s\n' "${pair#*=}" "$4"
      fi
    done
    ;;
  '3:remote get-url origin') printf '%s\n' "${FAKE_GIT_ORIGIN:-git@github.com:ckm-php/ckm-dev.git}" ;;
  '5:remote get-url --push --all origin')
    printf '%s\n' "${FAKE_GIT_PUSH_URLS:-${FAKE_GIT_ORIGIN:-git@github.com:ckm-php/ckm-dev.git}}"
    ;;
  '3:rev-list --count origin/main..HEAD') printf '%s\n' "${FAKE_GIT_AHEAD:-0}" ;;
  '2:show HEAD:catalog/catalog-v1.json') cat "$FAKE/committed.json" ;;
  '2:show HEAD:catalog/payload-v1.json') cat "$FAKE/committed-payload.json" ;;
  '2:show HEAD:Cargo.toml' | '2:show HEAD:Cargo.lock' | '2:show HEAD:crates/ck-core/src/catalog/trust.rs')
    cat "$FAKE/tree/${2#HEAD:}"
    ;;
  '5:log --full-history --format=%H -- catalog/catalog-v1.json')
    [[ -z ${FAKE_GIT_LOG_FAIL:-} ]] || exit 128
    cat "$FAKE/history/order"
    ;;
  '2:show '*':catalog/catalog-v1.json')
    commit=${2%%:*}
    [[ $commit =~ ^[0-9a-f]{40}$ && -f $FAKE/history/$commit.json ]] || exit 128
    cat "$FAKE/history/$commit.json"
    ;;
  # The catalog commit names the two catalog files, and RELEASES.md third
  # when it changed; the version commit its three files. The message tells
  # them apart.
  '7:commit --only -m '* | '8:commit --only -m '*)
    if [[ $3 == -m && $4 =~ $message_re ]]; then
      [[ $5 == -- && $6 == catalog/payload-v1.json && $7 == catalog/catalog-v1.json && ($# == 7 || ${8:-} == RELEASES.md) ]] ||
        forbid "$@"
      printf '%s\n' "$*" >>"$FAKE/git.log"
      files=$(catalog_changes)
      if [[ $# == 8 ]] && ! cmp -s "$FAKE_REPO/RELEASES.md" "$FAKE/tree/RELEASES.md"; then
        files=$(printf 'RELEASES.md\n%s\n' "$files")
      fi
      if [[ -z $files ]]; then
        printf 'nothing to commit, working tree clean\n'
        exit 1
      fi
      sha=$(new_commit "$files")
      cp "$FAKE_REPO/catalog/catalog-v1.json" "$FAKE/committed.json"
      cp "$FAKE_REPO/catalog/payload-v1.json" "$FAKE/committed-payload.json"
      if [[ $# == 8 ]]; then
        cp "$FAKE_REPO/RELEASES.md" "$FAKE/tree/RELEASES.md"
      fi
      # Every committed envelope is in main's history once pushed; the restore
      # reads that history.
      cp "$FAKE/committed.json" "$FAKE/history/$sha.json"
      { printf '%s\n' "$sha"; cat "$FAKE/history/order"; } >"$FAKE/history/order.new"
      mv "$FAKE/history/order.new" "$FAKE/history/order"
      printf '[main %s] %s\n' "${sha:0:7}" "$4"
    elif [[ $3 == -m && $4 =~ $version_message_re ]]; then
      [[ $# == 8 && $5 == -- && "$6 $7 $8" == "$VERSION_FILES" ]] || forbid "$@"
      printf '%s\n' "$*" >>"$FAKE/git.log"
      files=$(version_changes)
      if [[ -z $files ]]; then
        printf 'nothing to commit, working tree clean\n'
        exit 1
      fi
      sha=$(new_commit "$files")
      for f in $VERSION_FILES; do
        cp "$FAKE_REPO/$f" "$FAKE/tree/$f"
      done
      printf '[main %s] %s\n' "${sha:0:7}" "$4"
    else
      forbid "$@"
    fi
    ;;
  '3:push origin '*)
    [[ $3 =~ ^[0-9a-f]{40}:refs/heads/main$ ]] || forbid "$@"
    printf '%s\n' "$*" >>"$FAKE/git.log"
    sha=${3%%:*}
    if [[ ! -f $FAKE/git/$sha.parent ]]; then
      printf 'error: src refspec %s does not match any\n' "$sha" >&2
      exit 1
    fi
    if [[ -n ${FAKE_PUSH_REJECT:-} ]]; then
      printf ' ! [rejected]        %s (fetch first)\n' "$3" >&2
      exit 1
    fi
    if [[ $(cat "$FAKE/git/$sha.parent") != "$(main_sha)" ]]; then
      printf ' ! [rejected]        %s (non-fast-forward)\n' "$3" >&2
      exit 1
    fi
    printf '%s\n' "$sha" >"$FAKE/git/pushed"
    ;;
  *) forbid "$@" ;;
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

# The sandbox's ck-release: the payload (full, or on a base envelope),
# notes, assets, version check, sign and verify behaviours release.sh relies
# on, each failing on request.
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
        version=${pair#*=}
        printf 'line\t%s\nphp\t%s\nversion\t%s\nbuild\t%s\n' "$3" "${version%%-*}" "$version" "${version#*-}"
        # FAKE_PHP_PATCHES: <line>=<branch or none>@<commit or none> for an
        # end-of-life line with security patches.
        source=none patches=none@none
        for pair in ${FAKE_PHP_PATCHES:-}; do
          if [[ ${pair%%=*} == "$3" ]]; then
            source=remi-php-src-security patches=${pair#*=}
          fi
        done
        printf 'patch_source\t%s\nbackports_branch\t%s\nbackports_commit\t%s\n' \
          "$source" "${patches%@*}" "${patches#*@}"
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
    releases='' sequence='' expires='' out='' notes='' app='' base='' drops='' drop_app=''
    while (($#)); do
      case $1 in
        --drop-app)
          drop_app=1
          shift
          continue
          ;;
        --releases) releases=$2 ;;
        --sequence) sequence=$2 ;;
        --expires) expires=$2 ;;
        --out) out=$2 ;;
        --notes) notes=$2 ;;
        --app) app=$2 ;;
        --base) base=$2 ;;
        --drop) drops+=" $2" ;;
        *) fail "unhandled: $1" ;;
      esac
      shift 2
    done
    [[ -z ${FAKE_PAYLOAD_FAIL:-} ]] || fail 'payload build failed'
    # As build_on: the base's entries are carried whole, the sequence is
    # the base's + 1, and a release the base lists is never measured again.
    kept='[]' base_app='null' base_seq=''
    if [[ -n $base ]]; then
      [[ -z $sequence ]] || fail 'the argument --sequence cannot be used with --base'
      base_payload=$(jq -j '.payload | @base64d' "$base")
      base_seq=$(jq -r .sequence <<<"$base_payload")
      sequence=$((base_seq + 1))
      kept=$(jq -c .runtimes <<<"$base_payload")
      base_app=$(jq -c '.app // null' <<<"$base_payload")
      for d in $drops; do
        [[ $(jq --arg t "$d" 'any(.[]; "\(.name)-\(.version)" == $t)' <<<"$kept") == true ]] ||
          fail "\`--drop $d\`: the base catalog (sequence $base_seq) lists no such release"
        kept=$(jq -c --arg t "$d" 'map(select("\(.name)-\(.version)" != $t))' <<<"$kept")
      done
      if [[ -n $drop_app ]]; then
        [[ $base_app != null ]] || fail '`--drop-app`: the base catalog has no app entry'
        base_app='null'
      fi
    else
      [[ -n $releases && -n $sequence ]] || fail '--releases and --sequence are required without --base'
      [[ -z $drops && -z $drop_app ]] || fail '--drop and --drop-app need --base'
    fi
    if [[ -n ${FAKE_PAYLOAD_WRONG:-} ]]; then
      sequence=$((sequence + 1))
    fi
    runtimes='[]'
    for dir in ${releases:+"$releases"/*/}; do
      tag=$(basename "$dir")
      [[ $tag != v[0-9]* ]] || fail "$tag: the app's release folder goes outside --releases"
      if [[ -n $base_seq && $(jq --arg t "$tag" 'any(.runtimes[]; "\(.name)-\(.version)" == $t)' <<<"$base_payload") == true ]]; then
        fail "${tag%%-*} ${tag#*-} is in the base catalog (sequence $base_seq) already"
      fi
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
    runtimes=$(jq -c --argjson kept "$kept" '$kept + .' <<<"$runtimes")
    # The app entry, as A2's read_app and app_entry make it: the folder
    # v<X.Y.Z> holds exactly its deb and SHA256SUMS, and its notes file is
    # required. With a base and no --app, the base's entry is carried.
    entry=$base_app
    if [[ -n $app ]]; then
      version=$(basename "$app")
      version=${version#v}
      deb="ck-dev_${version}_amd64.deb"
      [[ $(cd "$app" && ls -A | LC_ALL=C sort | paste -sd ' ') == "SHA256SUMS $deb" ]] ||
        fail "$app must hold exactly $deb and SHA256SUMS"
      [[ -n $notes && -f $notes/ck-dev-$version.txt ]] || fail "ck-dev-$version.txt is missing"
      entry=$(jq -nc --arg version "$version" --arg note "$(cat "$notes/ck-dev-$version.txt")" \
        --arg url "https://github.com/ckm-php/ckm-dev/releases/download/v$version/$deb" \
        --arg sha "$(sha256sum <"$app/$deb" | cut -d' ' -f1)" --argjson size "$(wc -c <"$app/$deb")" \
        '{version: $version, notes: $note, artifacts: [{os: "linux", arch: "x86_64", url: $url,
          sha256: $sha, size: $size, kind: "deb"}]}')
    fi
    jq -n --argjson sequence "$sequence" --arg expires "$expires" --argjson runtimes "$runtimes" --argjson app "$entry" \
      '{schema: 1, sequence: $sequence, expires: $expires, runtimes: $runtimes}
        + (if $app == null then {} else {app: $app} end)' >"$out"
    ;;
  'assets verify')
    shift 2
    payload='' app='' base='' releases=''
    while (($#)); do
      case $1 in
        --payload) payload=$2 ;;
        --releases) releases=$2 ;;
        --app) app=$2 ;;
        --base) base=$2 ;;
        *) fail "unhandled: $1" ;;
      esac
      shift 2
    done
    [[ -n $base || -n $releases ]] || fail '--releases is required without --base'
    [[ -z ${FAKE_ASSETS_FAIL:-} ]] || fail 'hash mismatch'
    carried_app=false
    # As assets.rs with a base: the sequence is the base's + 1, an entry
    # equal to the base's is carried and needs no file, any other needs its
    # release folder.
    if [[ -n $base ]]; then
      base_payload=$(jq -j '.payload | @base64d' "$base")
      [[ $(jq -r .sequence "$payload") == $(($(jq -r .sequence <<<"$base_payload") + 1)) ]] ||
        fail "the payload's sequence is not the base catalog's + 1"
      jq -r --argjson base "$base_payload" '.runtimes[] | select(. as $r | $base.runtimes | index($r) | not)
        | "\(.name)-\(.version)"' "$payload" |
        while IFS= read -r tag; do
          [[ -n $releases && -d $releases/$tag ]] ||
            fail "${tag%%-*} ${tag#*-} is not in the base catalog: pass its release folder with --releases"
        done
      carried_app=$(jq --argjson base "$base_payload" 'has("app") and .app == $base.app' "$payload")
    fi
    has_app=$(jq 'has("app")' "$payload")
    if [[ $carried_app == true ]]; then
      [[ -z $app ]] || fail "$app was passed with --app, but the payload's app entry is the base catalog's"
    else
      # As assets.rs: an app entry needs --app, and --app needs an entry.
      if [[ $has_app == true && -z $app ]]; then
        fail 'the payload has the app entry: pass its release folder with --app'
      fi
      if [[ $has_app == false && -n $app ]]; then
        fail "$app was passed with --app, but the payload has no app entry"
      fi
      if [[ -n $app ]]; then
        version=$(jq -r .app.version "$payload")
        [[ $(sha256sum <"$app/ck-dev_${version}_amd64.deb" | cut -d' ' -f1) == "$(jq -r '.app.artifacts[0].sha256' "$payload")" ]] ||
          fail "the app's deb does not match its entry"
      fi
    fi
    printf 'ok: artifacts match\n'
    ;;
  # The preview of sign's guard: FAKE_VERSION_STALE refuses a version that
  # is not newer, FAKE_DATED_EARLY a dated build (YYYYMMDD-NN) the catalog
  # is not ready for.
  'version check')
    name=$3 version=$4
    shift 4
    restore=''
    while (($#)); do
      case $1 in
        --catalog)
          [[ -f $2 ]] || fail "no catalog $2"
          shift 2
          ;;
        --restore)
          restore=1
          shift
          ;;
        *) fail "unhandled: $1" ;;
      esac
    done
    if [[ -z $restore && -n ${FAKE_VERSION_STALE:-} ]]; then
      fail "$name $version is not newer than $version, the newest $name version in the catalog, so no app would offer it; ck-release version next $name prints the next one"
    fi
    if [[ -n ${FAKE_DATED_EARLY:-} && $version =~ -[0-9]{8}-[0-9]{2}$ ]]; then
      fail "$name $version is a dated build, and the catalog does not offer app 1.0.0 or newer yet: release the app first (./release.sh desktop --release <x.y.z>)"
    fi
    printf 'ok: %s %s may be released\n' "$name" "$version"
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
  elif [[ $1 =~ ^(mysql|valkey|mailpit|composer|phpmyadmin|adminer|node|postgresql)- ]]; then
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
  cp "$repo/catalog/payload-v1.json" "$FAKE/committed-payload.json"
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

# The checkout and its committed copy (the fake git's tree) at app version
# <version>: Cargo.toml's workspace version and each ck-* package of
# Cargo.lock, found by name, so the command's own rule (no source) is
# checked against another one.
app_at() { # <version>
  local f
  sed -i -E "/^\[workspace\.package\]$/,/^\[/ s/^version = \"[^\"]*\"$/version = \"$1\"/" "$repo/Cargo.toml"
  awk -v v="$1" '/^name = "ck-/ { ck = 1; print; next }
    ck && /^version = / { print "version = \"" v "\""; ck = 0; next }
    { ck = 0; print }' "$repo/Cargo.lock" >"$repo/Cargo.lock.new"
  mv "$repo/Cargo.lock.new" "$repo/Cargo.lock"
  for f in Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs; do
    cp "$repo/$f" "$FAKE/tree/$f"
  done
}

set_min() { # <sequence>: MIN_SEQUENCE in the checkout and its committed copy
  sed -i -E "s/^pub const MIN_SEQUENCE: u64 = [0-9]+;$/pub const MIN_SEQUENCE: u64 = $1;/" \
    "$repo/crates/ck-core/src/catalog/trust.rs"
  cp "$repo/crates/ck-core/src/catalog/trust.rs" "$FAKE/tree/crates/ck-core/src/catalog/trust.rs"
}

# An app release the command can run without a version commit: Cargo.toml
# at FAKE_APP_VERSION, the floor at the served sequence and its notes.
release_ready() {
  set_min 2
  printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
}

# A published app release v<version>, attested by the app's build, and its
# entry in the served and committed catalog, as the fake payload build makes
# it.
plant_app() { # <version>
  local version=$1 deb="ck-dev_$1_amd64.deb" dir sha size n a b entry
  dir="$work/app-release"
  rm -rf "$dir"
  mkdir -p "$dir"
  printf 'fake deb %s\n' "$version" >"$dir/$deb"
  sha=$(sha256sum <"$dir/$deb" | cut -d' ' -f1)
  size=$(wc -c <"$dir/$deb")
  printf '%s  %s\n' "$sha" "$deb" >"$dir/SHA256SUMS"
  n=$(($(cat "$FAKE/counter") + 1))
  cp "$dir/$deb" "$FAKE/assets/$n"
  a=$(jq -nc --argjson id "$n" --arg name "$deb" --arg d "sha256:$sha" '{id: $id, name: $name, state: "uploaded", digest: $d}')
  n=$((n + 1))
  cp "$dir/SHA256SUMS" "$FAKE/assets/$n"
  b=$(jq -nc --argjson id "$n" --arg d "sha256:$(sha256sum <"$dir/SHA256SUMS" | cut -d' ' -f1)" \
    '{id: $id, name: "SHA256SUMS", state: "uploaded", digest: $d}')
  printf '%s\n' "$n" >"$FAKE/counter"
  jq --arg tag "v$version" --arg name "$APP_TITLE" --argjson a "$a" --argjson b "$b" \
    '. + [{id: 900, tag_name: $tag, name: $name, draft: false, published_at: "2026-12-20T10:00:00Z", assets: [$a, $b]}]' \
    "$FAKE/releases.json" >"$FAKE/r.json"
  mv "$FAKE/r.json" "$FAKE/releases.json"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/v$version"
  printf 'desktop-build.yml\n' >"$FAKE/signers/v$version"
  printf 'Test notes for CK Dev %s.\n' "$version" >"$repo/catalog/notes/ck-dev-$version.txt"
  entry=$(jq -nc --arg version "$version" --arg note "Test notes for CK Dev $version." --arg sha "$sha" \
    --argjson size "$size" --arg url "https://github.com/ckm-php/ckm-dev/releases/download/v$version/$deb" \
    '{version: $version, notes: $note, artifacts: [{os: "linux", arch: "x86_64", url: $url,
      sha256: $sha, size: $size, kind: "deb"}]}')
  jq --argjson app "$entry" '. + {app: $app}' "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
  mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
  publish_payload
}

reset() {
  rm -rf -- "$state" "$repo" "$FAKE" "$work/home/.ck-dev-keys"
  mkdir -p "$state" "$FAKE/tags" "$FAKE/assets" "$FAKE/platforms" "$FAKE/signers" "$FAKE/history" "$FAKE/git" \
    "$FAKE/tree/crates/ck-core/src/catalog" \
    "$repo/catalog/notes" \
    "$repo/build/php" "$repo/build/nginx" "$repo/build/mysql" "$repo/build/valkey" "$repo/build/mailpit" \
    "$repo/build/composer" "$repo/build/phpmyadmin" "$repo/build/adminer" "$repo/build/node/lines" "$repo/build/postgresql" \
    "$repo/target/debug" "$repo/crates/ck-core/src/catalog"
  cp "$REPO_ROOT/release.sh" "$repo/release.sh"
  # The tracked placeholder, committed as it is in the repository.
  cp "$REPO_ROOT/RELEASES.md" "$repo/RELEASES.md"
  cp "$REPO_ROOT/RELEASES.md" "$FAKE/tree/RELEASES.md"
  # The real files, so the version and MIN_SEQUENCE are read from their real
  # layout; only the version is changed, to prove it is the one read.
  cp "$REPO_ROOT/Cargo.toml" "$repo/Cargo.toml"
  cp "$REPO_ROOT/Cargo.lock" "$repo/Cargo.lock"
  cp "$REPO_ROOT/crates/ck-core/src/catalog/trust.rs" "$repo/crates/ck-core/src/catalog/trust.rs"
  app_at "$FAKE_APP_VERSION"
  cp "$REPO_ROOT/build/php/plan-matrix.sh" "$REPO_ROOT/build/php/refresh-pins.sh" "$repo/build/php/"
  cp "$REPO_ROOT/build/platforms.sh" "$repo/build/"
  # Today's switch (D37): Linux only. The tags published before it keep
  # their two archives, so every scenario signs a mixed catalog.
  set_active '["linux"]'
  printf 'linux-x86_64 macos-aarch64\n' >"$FAKE/platforms/php-8.5.13-ck1"
  printf 'linux-x86_64 macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
  cp -R "$REPO_ROOT/build/php/lib" "$repo/build/php/lib"
  cp "$REPO_ROOT/catalog/php-lines.json" "$REPO_ROOT/catalog/sources.lock.json" "$repo/catalog/"
  cp "$REPO_ROOT/catalog/notes/README.md" "$repo/catalog/notes/"
  for tag in "$PHP_TAG" "$PHP84_TAG" "$PHP82_TAG" "$NGINX_TAG" "$MYSQL_TAG" "$VALKEY_TAG" "$MAILPIT_TAG" "$COMPOSER_TAG" \
    "$PHPMYADMIN_TAG" "$ADMINER_TAG" "$NODE16_TAG" "$NODE22_TAG" "$POSTGRESQL_TAG"; do
    printf 'Test notes for %s.\n' "$tag" >"$repo/catalog/notes/$tag.txt"
  done
  printf '%s\n' "${NGINX_TAG#nginx-}" >"$repo/build/nginx/version"
  printf '%s\n' "${MYSQL_TAG#mysql-}" >"$repo/build/mysql/version"
  printf '%s\n' "${VALKEY_TAG#valkey-}" >"$repo/build/valkey/version"
  printf '%s\n' "${MAILPIT_TAG#mailpit-}" >"$repo/build/mailpit/version"
  printf '%s\n' "${COMPOSER_TAG#composer-}" >"$repo/build/composer/version"
  printf '%s\n' "${PHPMYADMIN_TAG#phpmyadmin-}" >"$repo/build/phpmyadmin/version"
  printf '%s\n' "${ADMINER_TAG#adminer-}" >"$repo/build/adminer/version"
  printf '%s\n' "${NODE16_TAG#node-}" >"$repo/build/node/lines/16"
  printf '%s\n' "${NODE22_TAG#node-}" >"$repo/build/node/lines/22"
  printf '%s\n' "${POSTGRESQL_TAG#postgresql-}" >"$repo/build/postgresql/version"
  write_ck_stub
  : >"$FAKE/gh.log"
  : >"$FAKE/ck.log"
  : >"$FAKE/git.log"
  printf '0\n' >"$FAKE/git/count"
  printf '1000\n' >"$FAKE/counter"
  : >"$FAKE/history/order"
  printf '[]\n' >"$FAKE/runs.json"
  jq -n '[{id: 1, tag_name: "php-8.5.13-ck1", name: "PHP 8.5.13-ck1", draft: false, published_at: "2026-12-01T10:00:00Z"},
          {id: 2, tag_name: "nginx-1.30.8-ck1", name: "Nginx 1.30.8-ck1", draft: false, published_at: "2026-12-02T10:00:00Z"}]' \
    >"$FAKE/releases.json"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/php-8.5.13-ck1"
  printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/nginx-1.30.8-ck1"
  write_baseline
  move_main "$HEAD_A"
  unset FAKE_CI_LATE FAKE_CI_NONE FAKE_PUSH_REJECT FAKE_GIT_BRANCH FAKE_GIT_DETACHED FAKE_GIT_ORIGIN FAKE_GIT_AHEAD
  unset FAKE_LOCAL_HEAD FAKE_GIT_STATUS FAKE_FAIL_WORKFLOWS FAKE_PENDING_WORKFLOWS \
    FAKE_VIEW_SHA FAKE_CREATED_AT FAKE_KILL_AFTER_DISPATCH FAKE_DISPATCH_FAIL \
    FAKE_DUP_DISPATCH FAKE_STRANGER_DISPATCH FAKE_WORKFLOW_NOISE FAKE_EXTRA_FOLDER \
    FAKE_PUBLISH_DRAFT FAKE_UPLOAD_FAIL_ONCE FAKE_ATTEST_FAIL FAKE_NOTES_BAD \
    FAKE_PAYLOAD_FAIL FAKE_PAYLOAD_WRONG FAKE_PAYLOAD_DROP FAKE_ASSETS_FAIL GH_ENV_JSON FAKE_DISPATCH_AT \
    CK_RELEASE_MAX_POLLS FAKE_DESKTOP_DEB FAKE_DESKTOP_INSTALL FAKE_DESKTOP_DRAFT_JOB \
    FAKE_DRAFT_OTHER_DEB FAKE_DRAFT_BAD_SUMS FAKE_DRAFT_EXTRA_ASSET FAKE_DRAFT_DECOY \
    FAKE_DRAFT_NOT_DRAFT FAKE_ARTIFACT_EXTRA FAKE_NEW_PLATFORMS FAKE_GIT_LOG_FAIL FAKE_SWITCH_ON_PUBLISH \
    FAKE_PUBLISH_AFTER_VIEWS FAKE_DRAFT_SWAP_ON_VIEW FAKE_PUBLISHED_OTHER_DEB FAKE_PUBLISH_TAG_AT FAKE_NOT_LATEST \
    FAKE_APP_MUTABLE FAKE_CI_AT FAKE_CI_CONCLUSION \
    FAKE_CI_RERUN_CONCLUSION FAKE_CI_RERUN_LAG FAKE_CI_RERUN_REFUSED FAKE_VERSION_STALE FAKE_DATED_EARLY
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
# The deadline counts whole seconds from `date +%s`, so a 1 s wait can end
# almost at once; the draft checks between two looks need more than that.
export CK_RELEASE_PUBLISH_WAIT=5
export FAKE_PHP_VERSIONS="8.5=${PHP_TAG#php-} 8.4=${PHP84_TAG#php-} 8.3=8.3.38-ck1 8.2=${PHP82_TAG#php-}"
# Even a real git reached by mistake finds no repository: GIT_DIR names a
# folder that does not exist, and no search goes above the sandbox.
export GIT_DIR="$work/no-repository" GIT_CEILING_DIRECTORIES="$work"
if [[ $(command -v git) != "$bin/git" || $(command -v gh) != "$bin/gh" ]]; then
  printf 'release-selftest: the fake git and gh must come first on PATH; stopping before any scenario\n' >&2
  exit 1
fi

# --- The fake git refuses every write but the catalog commit and its
# fast-forward push to main, and runs nowhere but in the sandbox checkout.
reset
forbidden_git() { # <git arguments...>
  local status=0
  (cd "$repo" && git "$@" >/dev/null 2>&1) || status=$?
  assert_equals "the fake git refuses: git $*" "$status" 99
}
forbidden_git push --force origin "$HEAD_A:refs/heads/main"
forbidden_git push origin "+$HEAD_A:refs/heads/main"
forbidden_git push origin "$HEAD_A:refs/heads/release"
forbidden_git push origin HEAD:refs/heads/main
forbidden_git commit -am 'chore(catalog): catalog sequence 3 (x)'
forbidden_git commit --only -m 'another message' -- catalog/payload-v1.json catalog/catalog-v1.json
forbidden_git commit --only -m 'chore(catalog): catalog sequence 3 (x)' -- catalog/payload-v1.json catalog/catalog-v1.json README.md
forbidden_git commit --only -m 'chore(catalog): catalog sequence 3 (x)' -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md README.md
forbidden_git commit --only -m 'chore(catalog): catalog sequence 3 (x)' -- catalog/payload-v1.json catalog/catalog-v1.json Cargo.toml
forbidden_git add catalog/payload-v1.json
forbidden_git reset --hard
forbidden_git commit --only -m 'App version 0.3' -- Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs
forbidden_git commit --only -m 'App version 0.3.0' -- Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs README.md
forbidden_git commit --only -m 'App version 0.3.0' -- Cargo.toml Cargo.lock README.md
forbidden_git commit -a -m 'App version 0.3.0' -- Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs
forbidden_git add -- catalog/notes/ck-dev-0.3.0.txt
status=0
(cd "$work" && git status --porcelain >/dev/null 2>&1) || status=$?
assert_equals "the fake git refuses to run outside the sandbox checkout" "$status" 99
assert_equals "every refusal is logged" "$(grep -c '^FORBIDDEN git ' "$FORBIDDEN_LOG")" 17
assert_equals "and nothing was written" "$(git_log)" ''
: >"$FORBIDDEN_LOG"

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
assert_equals "a runtime release downloads and attests only its own tag" \
  "$(grep '^release download' "$FAKE/gh.log" | LC_ALL=C sort -u | paste -sd ,) $(log_count 'attest ')" "release download $PHP_TAG 1"
assert_contains "and builds on the served catalog, passed as --base, with only its own release" "$(ck_log)" \
  "--base $state/work/php-8.5/served.json --releases $state/work/php-8.5/releases"
assert_absent "with no sequence of its own" "$(ck_log)" '--sequence'
assert_contains "the assets check gets the same base" "$(ck_log)" \
  "assets verify --payload $state/work/php-8.5/payload.json --base $state/work/php-8.5/served.json --releases $state/work/php-8.5/releases"
assert_contains "the version is checked against the served catalog" "$(ck_log)" "version check php ${PHP_TAG#php-} --catalog"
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
push_sha=$(jstate php-8.5 .catalog_push_commit)
assert_equals "one commit of exactly the two catalog files and RELEASES.md with the fixed message, then its fast-forward push" \
  "$(git_log)" \
  "commit --only -m chore(catalog): catalog sequence 3 (php ${PHP_TAG#php-}) -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md
push origin $push_sha:refs/heads/main"
assert_equals "main is at the catalog commit, on top of the head it was prepared at" \
  "$(pushed) $(cat "$FAKE/git/$push_sha.parent")" "$push_sha $HEAD_A"
assert_equals "the commit holds the catalog GitHub serves" \
  "$(cmp -s "$FAKE/committed.json" "$FAKE/served.json" && cmp -s "$FAKE/committed-payload.json" "$repo/catalog/payload-v1.json" && echo same)" same
assert_contains "the report names main's new head" "$OUT" \
  "Sequence 3 (php ${PHP_TAG#php-}) is on main at $push_sha; nothing is left to do."
assert_absent "it prints no commands to run by hand" "$OUT" 'git commit -m'
assert_equals "the job is done and holds no marker" "$(jstate php-8.5 .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'done free'
assert_equals "no forbidden git call" "$(forbidden)" ''
must_refuse "--restart is refused after publishing" 'is published; --restart is refused' php 8.5 --restart
must_pass "the same command again, with main unmoved" php 8.5
assert_contains "finds nothing left to do" "$OUT" "is on main at $push_sha; nothing is left to do."
assert_equals "and commits or pushes nothing more" "$(git_count commit) $(git_count push)" '1 1'
must_pass "status after the push" status
assert_contains "names the job's commit on main" "$OUT" "next: nothing to do; sequence 3 is on main at $push_sha"
assert_absent "and no commit line" "$OUT" 'commit and push'
move_main "$HEAD_B"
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
assert_equals "only the new mysql archive attests" "$(log_count 'attest ')" 1
assert_equals "every attestation check requires the main ref" "$(log_count '.yml refs/heads/main')" 1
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
move_main "$HEAD_B"
must_pass "a re-sign attests the listed mailpit against repack-publish" re-sign
assert_equals "the re-sign keeps mailpit" "$(payload_runtimes)" "$MAILPIT_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1"
publish_payload
move_main "$HEAD_C"
printf 'mailpit-publish.yml\n' >"$FAKE/signers/$MAILPIT_TAG"
must_refuse "a mailpit release attested by another workflow is refused" \
  "the attestation of $MAILPIT_TAG-linux-x86_64.tar.gz does not verify against repack-publish.yml" re-sign
assert_equals "nothing more is uploaded" "$(log_count 'release upload')" 2

# --- Composer, phpMyAdmin and Adminer: the same repack pair under their own
# names; each catalog entry is one Linux archive attested against
# repack-publish.
for name in composer phpmyadmin adminer; do
  reset
  plant_key
  # Read after reset, which loops over the tags in its own `tag`.
  case $name in
    composer) repack_tag=$COMPOSER_TAG ;;
    phpmyadmin) repack_tag=$PHPMYADMIN_TAG ;;
    adminer) repack_tag=$ADMINER_TAG ;;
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
  move_main "$HEAD_B"
  printf '%s-publish.yml\n' "$name" >"$FAKE/signers/$repack_tag"
  must_refuse "a $name release attested by another workflow is refused" \
    "the attestation of $repack_tag-linux-x86_64.tar.gz does not verify against repack-publish.yml" re-sign
done

# --- PostgreSQL: its own build and publish pair, Linux only, a two-number
# version.
reset
plant_key
must_pass "postgresql runs to the checked catalog" postgresql
nonce=$(jstate postgresql .build_nonce)
assert_contains "the postgresql build carries only the request" "$(gh_log)" \
  "workflow run postgresql-build.yml -R ckm-php/ckm-dev --ref main -f request=$nonce"
build_run=$(jstate postgresql .build_run_id)
assert_contains "postgresql's candidate is named by run attempt" "$(gh_log)" \
  "run download $build_run -n postgresql-release-set-1"
assert_contains "the postgresql publish gets that build and commit" "$(gh_log)" \
  "workflow run postgresql-publish.yml -R ckm-php/ckm-dev --ref main -f run_id=$build_run -f commit=$HEAD_A -f request="
assert_contains "the new postgresql attests against postgresql-publish" "$(gh_log)" \
  "attest $POSTGRESQL_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/postgresql-publish.yml refs/heads/main"
assert_equals "the postgresql payload holds the whole set, Linux only for the new one" \
  "$(payload_runtimes) $(jq -r '.runtimes[] | select(.name == "postgresql") | [.artifacts[] | "\(.os)-\(.arch)"] | join(" ")' \
    "$repo/catalog/payload-v1.json")" "nginx-1.30.8-ck1,php-8.5.13-ck1,$POSTGRESQL_TAG linux-x86_64"
assert_contains "the postgresql commit hint" "$OUT" "catalog sequence 3 (postgresql ${POSTGRESQL_TAG#postgresql-})"
publish_payload
move_main "$HEAD_B"
must_refuse "the last postgresql needs --last" 'is the last postgresql version' \
  withdraw postgresql "${POSTGRESQL_TAG#postgresql-}"
must_refuse "a postgresql version of three numbers is refused" 'not a postgresql release version: 18.8.1-20261231-01' \
  withdraw postgresql 18.8.1-20261231-01
must_pass "with --last it goes" withdraw postgresql "${POSTGRESQL_TAG#postgresql-}" --last
assert_equals "the set holds no postgresql" "$(payload_runtimes)" 'nginx-1.30.8-ck1,php-8.5.13-ck1'
publish_payload
move_main "$HEAD_C"
must_pass "restore brings it back from its release" restore postgresql "${POSTGRESQL_TAG#postgresql-}"
assert_contains "the restored postgresql attests against postgresql-publish" "$(gh_log)" \
  "attest $POSTGRESQL_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/postgresql-publish.yml"
assert_equals "it is back" "$(payload_runtimes)" "nginx-1.30.8-ck1,php-8.5.13-ck1,$POSTGRESQL_TAG"

# --- Node: one job per major through the repack pair, with the name and the
# major on both dispatches; each major is a line of its own.
reset
plant_key
must_pass "node 16 runs to the checked catalog" node 16
nonce=$(jstate node-16 .build_nonce)
assert_contains "the repack build names node and its major" "$(gh_log)" \
  "workflow run repack-build.yml -R ckm-php/ckm-dev --ref main -f name=node -f line=16 -f request=$nonce"
assert_contains "the run title carries the major" \
  "$(jq -r '.[] | select(.workflow == "repack-build.yml") | .displayTitle' "$FAKE/runs.json")" "Repack build node 16 $nonce"
build_run=$(jstate node-16 .build_run_id)
assert_contains "node's candidate is named by its name and run attempt" "$(gh_log)" \
  "run download $build_run -n node-release-set-1"
assert_contains "the repack publish names node, its major and that build" "$(gh_log)" \
  "workflow run repack-publish.yml -R ckm-php/ckm-dev --ref main -f name=node -f line=16 -f run_id=$build_run -f commit=$HEAD_A -f request="
assert_contains "the new node attests against repack-publish" "$(gh_log)" \
  "attest $NODE16_TAG-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/repack-publish.yml refs/heads/main"
assert_equals "the node payload holds the whole set" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,$NODE16_TAG,php-8.5.13-ck1"
assert_contains "the version is checked against the served catalog" "$(ck_log)" "version check node ${NODE16_TAG#node-} --catalog"
assert_contains "the node commit hint" "$OUT" "catalog sequence 3 (node ${NODE16_TAG#node-})"
assert_equals "the job is node-16 at its line" "$(jstate node-16 .kind) $(jstate node-16 .line) $(jstate node-16 .phase)" 'node 16 done'
must_pass "status names the major's command" status
assert_contains "status resumes the major" "$OUT" 'node-16: done (./release.sh node 16,'
reset
must_refuse "a major we do not build is refused before any dispatch" \
  'Node 18 is not a major we build: no build/node/lines/18' node 18
must_refuse "a major that is not a number is refused" 'not a Node major: ../16' node ../16
must_refuse "node needs its major" 'usage: ./release.sh node <major>' node --build-only
printf '%s\n' "${NODE22_TAG#node-}" >"$repo/build/node/lines/16"
must_refuse "a lines file of another major is refused" \
  "build/node/lines/16 holds Node ${NODE22_TAG#node-}, not a 16.x version" node 16
assert_absent "none dispatched anything" "$(gh_log)" 'workflow run'

# Several majors and PostgreSQL in one command; a withdraw counts each major
# on its own.
reset
plant_key
must_pass "node 16, node 22 and postgresql in one command" node 16 node 22 postgresql
assert_contains "it ends with the summary" "$OUT" 'BATCH DONE: node 16 node 22 postgresql'
assert_equals "one build each, each with its major" \
  "$(log_count 'repack-build.yml -R ckm-php/ckm-dev --ref main -f name=node -f line=16') $(log_count 'repack-build.yml -R ckm-php/ckm-dev --ref main -f name=node -f line=22') $(log_count 'workflow run postgresql-build.yml')" \
  '1 1 1'
assert_equals "three catalog commits in turn" \
  "$(grep '^commit ' "$FAKE/git.log" | sed -E 's/.*catalog sequence ([0-9]+) \(([a-z]+) .*/\1 \2/' | paste -sd ,)" \
  '3 node,4 node,5 postgresql'
assert_equals "main's catalog holds all three" "$(payload_runtimes)" \
  "nginx-1.30.8-ck1,$NODE16_TAG,$NODE22_TAG,php-8.5.13-ck1,$POSTGRESQL_TAG"
assert_equals "every job is done" "$(jstate node-16 .phase) $(jstate node-22 .phase) $(jstate postgresql .phase)" 'done done done'
must_pass "the same command again" node 16 node 22 postgresql
assert_contains "skips the released majors" "$OUT" "$NODE22_TAG is already released"
must_refuse "node needs its major in a several-job command" 'node takes its major' node 16 node postgresql
must_refuse "a major named twice is refused" 'job node-16 is named twice' node 16 valkey node 16
publish_payload
move_main "$HEAD_B"
must_refuse "the last Node 16 needs --last while Node 22 stays" 'is the last Node 16 version' \
  withdraw node "${NODE16_TAG#node-}"
assert_contains "the hint names the --last command" "$OUT" "./release.sh withdraw node ${NODE16_TAG#node-} --last"
must_pass "with --last Node 16 goes" withdraw node "${NODE16_TAG#node-}" --last
assert_equals "Node 22 stays" "$(payload_runtimes)" "nginx-1.30.8-ck1,$NODE22_TAG,php-8.5.13-ck1,$POSTGRESQL_TAG"

reset
set_active '["linux","macos"]'
must_pass "with macOS active, mailpit still builds Linux only" mailpit --build-only
must_pass "and valkey too" valkey --build-only
must_pass "and composer too" composer --build-only
must_pass "and phpmyadmin too" phpmyadmin --build-only
must_pass "and adminer too" adminer --build-only
must_pass "and a Node major too" node 22 --build-only
must_pass "and postgresql too" postgresql --build-only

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
# refused before the sign by a full build (--full, or a re-sign); a plain
# runtime job carries the entry as signed, without downloading it.
reset
plant_key
printf 'macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
must_pass "a plain php job carries the kept nginx entry as signed" php 8.5
assert_absent "without downloading its release" "$(gh_log)" 'release download nginx-1.30.8-ck1'
reset
plant_key
printf 'macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
must_refuse "php 8.5 --full catches a kept tag that lost an archive" \
  'a kept runtime differs from the published catalog' php 8.5 --full
assert_equals "the php job holds before the payload" "$(jstate php-8.5 .phase)" catalog-pinned
assert_equals "nothing is uploaded" "$(log_count 'release upload')" 0
reset
plant_key
printf 'macos-aarch64\n' >"$FAKE/platforms/nginx-1.30.8-ck1"
must_refuse "and so does a re-sign" 'a kept runtime differs from the published catalog' re-sign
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
move_main "$HEAD_B"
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
# Pushing moves main, which would strand 8.4's candidate: the commit waits.
must_refuse "php 8.5 does not push while 8.4 waits to be published" \
  'job php-8.4 (phase candidate-ready) is not published yet' php 8.5
assert_contains "it prints the commit by hand" "$OUT" \
  "git commit -m \"chore(catalog): catalog sequence 3 (php ${PHP_TAG#php-})\" -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md"
assert_equals "8.5 waits at its commit, 8.4 at its candidate, nothing committed" \
  "$(jstate php-8.5 .phase) $(jstate php-8.4 .phase) $(git_count commit)" 'checked candidate-ready 0'
must_refuse "8.4 publishes, then stops before its catalog step" 'the checkout has local changes' php 8.4
assert_equals "8.4 is published" "$(jstate php-8.4 .phase)" published
must_pass "then 8.5 commits and pushes" php 8.5
must_pass "and 8.4 takes the catalog on from there" php 8.4
assert_equals "two commits at sequences 3 and 4, each pushed" \
  "$(git_count 'commit --only -m chore(catalog): catalog sequence 3 ') $(git_count 'commit --only -m chore(catalog): catalog sequence 4 ') $(git_count push)" \
  '1 1 2'
assert_equals "main's catalog holds both lines" "$(payload_runtimes)" "nginx-1.30.8-ck1,$PHP84_TAG,php-8.5.13-ck1,$PHP_TAG"

# --- An end-of-life line's backports are checked against Remi's branch
# before anything is dispatched (read-only); the owner may release anyway
# with a reason, which the job keeps.
reset
REMI_PIN=4444444444444444444444444444444444444444
REMI_NEW=5555555555555555555555555555555555555555
export FAKE_PHP_PATCHES='8.2=none@none'
export FAKE_REMI_HEADS="8.2=$REMI_NEW"
must_refuse "a line without a pin is refused once Remi has its branch" \
  "now has PHP-8.2-security-backports (head $REMI_NEW), and PHP 8.2 has no backports pin" php 8.2 --build-only
assert_contains "it names the way out" "$OUT" 'run build/php/refresh-pins.sh php-patches 8.2 --commit'
export FAKE_PHP_PATCHES="8.2=PHP-8.2-security-backports@$REMI_PIN"
must_refuse "a pin the branch has moved past is refused" \
  "the head of Remi's PHP-8.2-security-backports is $REMI_NEW, and PHP 8.2's backports are pinned at $REMI_PIN" \
  php 8.2 --build-only
unset FAKE_REMI_HEADS
must_refuse "a pin whose branch is gone is refused" \
  "no longer has PHP-8.2-security-backports" php 8.2 --build-only
export FAKE_REMI_FAIL=1
must_refuse "an unreadable branch is refused, never taken for none" \
  "cannot read Remi's PHP-8.2-security-backports branch" php 8.2 --build-only
unset FAKE_REMI_FAIL
must_refuse "the override needs a reason" 'the reason goes right after it' php 8.2 --allow-stale-backports
must_refuse "the override is for php jobs" '--allow-stale-backports is for php jobs' \
  nginx --allow-stale-backports 'x'
must_refuse "and for one job at a time" '--allow-stale-backports goes with one job at a time' \
  php 8.2 nginx --allow-stale-backports 'x'
assert_absent "none of them dispatched anything" "$(gh_log)" 'workflow run'
assert_equals "each read Remi's branch for the line only" \
  "$(sort -u "$FAKE/ls-remote.log")" 'refs/heads/PHP-8.2-security-backports'
export FAKE_REMI_HEADS="8.2=$REMI_NEW"
must_pass "the owner releases a stale pin anyway, with a reason" \
  php 8.2 --build-only --allow-stale-backports 'reviewed: the new head only changes tests'
assert_contains "it warns" "$OUT" 'WARNING: the head of'
assert_equals "the job keeps the reason" "$(jstate php-8.2 .stale_backports_reason)" \
  'reviewed: the new head only changes tests'
assert_contains "and what was stale" "$(jstate php-8.2 .stale_backports)" "pinned at $REMI_PIN"
reset
export FAKE_PHP_PATCHES="8.2=PHP-8.2-security-backports@$REMI_PIN" FAKE_REMI_HEADS="8.2=$REMI_PIN"
must_pass "a pin at the branch head is released" php 8.2 --build-only
assert_equals "with nothing recorded" "$(jstate php-8.2 '.stale_backports_reason // "none"')" none
reset
export FAKE_PHP_PATCHES='8.2=none@none'
unset FAKE_REMI_HEADS
must_pass "a patched line with no branch while Remi has none is released" php 8.2 --build-only
unset FAKE_PHP_PATCHES
rm -f -- "$FAKE/ls-remote.log"
must_pass "a supported line reads no branch" php 8.5 --build-only
check "and makes no ls-remote" test ! -e "$FAKE/ls-remote.log"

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
move_main "$HEAD_B"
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
move_main "$HEAD_B"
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
move_main "$HEAD_B"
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
move_main "$HEAD_B"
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

# --- Two jobs never prepare or sign the catalog at once. php 8.5 stops in its
# prepare holding the catalog, with the checkout still clean (a prepared
# payload is a local change, which no other job starts on).
reset
export FAKE_ASSETS_FAIL=1
must_refuse "php 8.5 stops in its catalog prepare" 'ck-release assets verify failed' php 8.5
unset FAKE_ASSETS_FAIL
assert_equals "it holds the catalog" "$(jstate php-8.5 .phase) $(cat "$state/catalog.owner")" 'catalog-pinned php-8.5'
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
assert_contains "the version comes from Cargo.toml" "$OUT" "(Cargo.toml is at $FAKE_APP_VERSION)"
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

# --- An app release in one command: the version commit, CI, the build and
# its draft, the owner's Publish click, the published release's check, then
# its signed catalog entry, committed and pushed. It never publishes, edits,
# deletes or uploads a release.
reset
plant_key
app_at 0.2.0
set_min 1
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
cp "$repo/Cargo.lock" "$work/lock-before"
export FAKE_DRAFT_DECOY=1 FAKE_PUBLISH_AFTER_VIEWS=2
must_pass "desktop --release 0.3.0 runs from the version commit to the signed catalog" desktop --release "$FAKE_APP_VERSION"
bump=$(jstate desktop .bump_commit)
push_sha=$(jstate desktop .catalog_push_commit)
assert_equals "two commits, each pushed: the version, then the catalog" "$(git_log)" \
  "commit --only -m App version $FAKE_APP_VERSION -- Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs
push origin $bump:refs/heads/main
commit --only -m chore(catalog): catalog sequence 3 (app $FAKE_APP_VERSION) -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md
push origin $push_sha:refs/heads/main"
assert_equals "the version commit holds the three version files, on main's head of the checks" \
  "$(paste -sd ' ' "$FAKE/git/$bump.files") $(cat "$FAKE/git/$bump.parent")" \
  "Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs $HEAD_A"
assert_equals "Cargo.toml's workspace version is the release's" \
  "$(grep -A1 '^\[workspace.package\]$' "$repo/Cargo.toml" | tail -n 1)" "version = \"$FAKE_APP_VERSION\""
assert_equals "Cargo.lock changes one version line per workspace member, and nothing else" \
  "$(diff "$work/lock-before" "$repo/Cargo.lock" | grep -E '^[<>]' | sed -E 's/^([<>]).*"(.*)"$/\1 \2/' | sort | uniq -c | sed 's/^ *//' | paste -sd ,)" \
  "7 < 0.2.0,7 > $FAKE_APP_VERSION"
assert_equals "MIN_SEQUENCE is raised to the served sequence" \
  "$(grep '^pub const MIN_SEQUENCE' "$repo/crates/ck-core/src/catalog/trust.rs")" 'pub const MIN_SEQUENCE: u64 = 2;'
check "the commit holds exactly the files in the checkout" \
  cmp -s "$repo/Cargo.lock" "$FAKE/tree/Cargo.lock"
assert_equals "the build ran at the version commit, in release mode" \
  "$(jq -r '[.[] | select(.workflow == "desktop-build.yml") | "\(.headSha) \(.release)"] | join(",")' "$FAKE/runs.json")" "$bump true"
assert_contains "it dispatches release=true with its request" "$(gh_log)" \
  "workflow run desktop-build.yml -R ckm-php/ckm-dev --ref main -f release=true -f request=$(jstate desktop .build_nonce)"
draft_id=$(jq -r --arg m "ck-dev-app-release:$(jstate desktop .build_run_id)/1:" \
  '.[] | select((.body // "") | contains($m)) | .id' "$FAKE/releases.json")
assert_equals "the draft is found by this run's marker, not the decoy of its tag" "$(jstate desktop .draft_id)" "$draft_id"
assert_contains "it hands the owner the Publish steps" "$OUT" 'Click "Publish release".'
assert_contains "it prints the draft's address" "$OUT" 'https://github.com/ckm-php/ckm-dev/releases/tag/untagged-0123abcd'
assert_contains "it waits by the draft's id" "$(gh_log)" "api release $draft_id"
assert_contains "it checks the published release" "$OUT" "published: v$FAKE_APP_VERSION at $bump"
assert_contains "GitHub shows it as the latest release" "$OUT" "GitHub shows v$FAKE_APP_VERSION as the latest release"
assert_equals "the draft's and the published deb attest against desktop-build" \
  "$(log_count "attest $APP_DEB ckm-php/ckm-dev/.github/workflows/desktop-build.yml refs/heads/main")" 3
assert_contains "the payload build takes the app release from outside the runtime releases" "$(ck_log)" \
  "--app $state/work/desktop/app/v$FAKE_APP_VERSION"
assert_contains "assets verify checks it too, on the served catalog" "$(ck_log)" \
  "assets verify --payload $state/work/desktop/payload.json --base $state/work/desktop/served.json --app $state/work/desktop/app/v$FAKE_APP_VERSION"
assert_contains "the app release builds on the served catalog" "$(ck_log)" "--base $state/work/desktop/served.json --app"
assert_absent "and passes no runtime releases" "$(ck_log)" '--releases'
assert_equals "it downloads only its own release" "$(grep '^release download' "$FAKE/gh.log" | paste -sd ,)" \
  "release download v$FAKE_APP_VERSION"
assert_equals "the catalog's app entry is the published deb with its notes" \
  "$(jq -c '.app | [.version, .notes, .artifacts[0].url, .artifacts[0].sha256, .artifacts[0].kind]' "$repo/catalog/payload-v1.json")" \
  "[\"$FAKE_APP_VERSION\",\"Test notes for CK Dev $FAKE_APP_VERSION.\",\"https://github.com/ckm-php/ckm-dev/releases/download/v$FAKE_APP_VERSION/$APP_DEB\",\"$deb_sha\",\"deb\"]"
assert_equals "the runtime set is unchanged, at the next sequence" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" '3 nginx-1.30.8-ck1,php-8.5.13-ck1'
assert_contains "the report says what the apps do" "$OUT" "CK Dev $FAKE_APP_VERSION is published and in the signed catalog"
assert_equals "its only write to GitHub besides dispatches is the catalog upload" "$(write_calls)" \
  'release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev --clobber'
assert_equals "no forbidden git call" "$(forbidden)" ''
assert_equals "the job is done and holds no marker" \
  "$(jstate desktop .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'done free'
must_pass "the same command again" desktop --release "$FAKE_APP_VERSION"
assert_contains "finds nothing left to do" "$OUT" "is on main at $push_sha; nothing is left to do."
assert_equals "and commits, pushes or builds nothing more" \
  "$(git_count commit) $(git_count push) $(log_count 'workflow run desktop-build.yml')" '2 2 1'
must_refuse "--restart is refused once published" 'this app release is published; --restart is refused' \
  desktop --release "$FAKE_APP_VERSION" --restart
must_pass "status after the release" status
assert_contains "names the catalog commit on main" "$OUT" "next: nothing to do; sequence 3 is on main at $push_sha"

# --- Every refusal of an app release comes before any edit, commit or
# dispatch.
reset
app_at 0.2.0
set_min 3
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
must_refuse "a floor above the served sequence is refused" \
  'MIN_SEQUENCE in crates/ck-core/src/catalog/trust.rs is 3, above the sequence GitHub serves (2)' \
  desktop --release "$FAKE_APP_VERSION"
set_min 1
rm "$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
must_refuse "the app's notes are required" "no release notes for CK Dev $FAKE_APP_VERSION" desktop --release "$FAKE_APP_VERSION"
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
must_refuse "a version below Cargo.toml's" 'v0.1.9 is lower than the version in Cargo.toml, 0.2.0' desktop --release 0.1.9
must_refuse "a version that is not x.y.z" 'not an app version: 0.3' desktop --release 0.3
must_refuse "--release needs its version" 'usage: ./release.sh desktop --release <x.y.z>' desktop --release
must_refuse "the version goes right after --release" 'the version goes right after --release' desktop --retry --release
printf '{"version":3,"job":"php-8.5","kind":"php","line":"8.5","phase":"candidate-ready"}\n' >"$state/jobs/php-8.5.json"
must_refuse "a runtime candidate not published yet holds the version commit" \
  'job php-8.5 (phase candidate-ready) is not published yet' desktop --release "$FAKE_APP_VERSION"
rm "$state/jobs/php-8.5.json"
plant_app "$FAKE_APP_VERSION"
printf 'Test notes for CK Dev 0.2.5.\n' >"$repo/catalog/notes/ck-dev-0.2.5.txt"
must_refuse "a release older than the catalog's app entry" "the published catalog already offers CK Dev $FAKE_APP_VERSION" \
  desktop --release 0.2.5
assert_equals "none of them committed, pushed or dispatched" "$(git_log)$(log_count 'workflow run')" '0'
check "Cargo.toml is untouched" cmp -s "$repo/Cargo.toml" "$FAKE/tree/Cargo.toml"

# --- The version commit's own refusals, and a commit made before the last
# command stopped, which is pushed, not made again.
reset
app_at 0.2.0
set_min 1
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
export FAKE_GIT_BRANCH=topic
must_refuse "a checkout on another branch stops the version commit" 'the checkout is on topic, not main; nothing was committed' \
  desktop --release "$FAKE_APP_VERSION"
unset FAKE_GIT_BRANCH
assert_equals "the job waits at its version commit, with nothing edited" \
  "$(jstate desktop .phase) $(cmp -s "$repo/Cargo.toml" "$FAKE/tree/Cargo.toml" && echo untouched)" 'bumping untouched'
must_pass "status reads the waiting version commit" status
assert_contains "and names the command that makes it" "$OUT" \
  "next: run ./release.sh desktop --release $FAKE_APP_VERSION to commit the version files"
export FAKE_GIT_STATUS=' M README.md'
must_refuse "another change in the checkout stops it" 'other changes than the version files' desktop --release "$FAKE_APP_VERSION"
unset FAKE_GIT_STATUS
printf '# a change of its own\n' >>"$repo/Cargo.lock"
cp "$repo/Cargo.lock" "$work/lock-foreign"
must_refuse "a change of its own in a version file stops it" 'Cargo.lock holds changes of its own besides the version' \
  desktop --release "$FAKE_APP_VERSION"
check "that change is kept" cmp -s "$repo/Cargo.lock" "$work/lock-foreign"
check "and the other version files are untouched" \
  cmp -s "$repo/Cargo.toml" "$FAKE/tree/Cargo.toml"
cp "$FAKE/tree/Cargo.lock" "$repo/Cargo.lock"
assert_equals "nothing is committed" "$(git_count commit)" 0
sed -i -E "/^\[workspace\.package\]$/,/^\[/ s/^version = \"[^\"]*\"$/version = \"$FAKE_APP_VERSION\"/" "$repo/Cargo.toml"
awk -v v="$FAKE_APP_VERSION" '/^name = "ck-/ { ck = 1; print; next }
  ck && /^version = / { print "version = \"" v "\""; ck = 0; next }
  { ck = 0; print }' "$repo/Cargo.lock" >"$work/lock" && mv "$work/lock" "$repo/Cargo.lock"
sed -i -E 's/^pub const MIN_SEQUENCE: u64 = [0-9]+;$/pub const MIN_SEQUENCE: u64 = 2;/' "$repo/crates/ck-core/src/catalog/trust.rs"
(cd "$repo" && git commit --only -m "App version $FAKE_APP_VERSION" -- Cargo.toml Cargo.lock crates/ck-core/src/catalog/trust.rs >/dev/null)
plant_key
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "the same command finds that commit and finishes" desktop --release "$FAKE_APP_VERSION"
assert_contains "it says so" "$OUT" 'found the version commit'
assert_equals "one version commit, pushed once, then the catalog commit and its push" \
  "$(git_count 'commit --only -m App version') $(git_count 'commit --only -m chore') $(git_count push)" '1 1 2'

# A refused push keeps the version commit; the same command pushes it.
reset
plant_key
app_at 0.2.0
set_min 1
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
export FAKE_PUSH_REJECT=1
must_refuse "a refused push stops after the version commit" 'was refused (nothing is ever forced)' desktop --release "$FAKE_APP_VERSION"
assert_equals "the job holds its version commit" "$(jstate desktop .phase)" bump-committed
assert_absent "and dispatched nothing" "$(gh_log)" 'workflow run'
must_pass "status reads the waiting push" status
assert_contains "and names the commit to push" "$OUT" \
  "next: run ./release.sh desktop --release $FAKE_APP_VERSION to push version commit $(jstate desktop .bump_commit) to main"
unset FAKE_PUSH_REJECT
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "the same command pushes it and finishes" desktop --release "$FAKE_APP_VERSION"
assert_equals "one version commit, two attempts at its push" \
  "$(git_count 'commit --only -m App version') $(grep -c "^push origin $(jstate desktop .bump_commit):" "$FAKE/git.log")" '1 2'

# A head that already holds the version and the floor needs no version
# commit: the build runs at it.
reset
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "an app release from an already bumped head" desktop --release "$FAKE_APP_VERSION"
assert_contains "it makes no version commit" "$OUT" 'no version commit is needed'
assert_equals "only the catalog commit and its push" "$(git_count commit) $(git_count push)" '1 1'
assert_equals "the build ran at that head" \
  "$(jq -r '[.[] | select(.workflow == "desktop-build.yml") | .headSha] | join(",")' "$FAKE/runs.json")" "$HEAD_A"

# --- The wait for the Publish click: bounded here, resumed by the same
# command, and a deb replaced on the draft or at the click stops the job
# before any catalog step.
reset
plant_key
release_ready
must_refuse "the wait ends while the draft is unpublished" 'is not published yet; publish it with the steps above' \
  desktop --release "$FAKE_APP_VERSION"
assert_equals "the job waits at the draft" "$(jstate desktop .phase)" drafted
check "the draft was looked at more than once" test "$(log_count "api release $(jstate desktop .draft_id)")" -gt 1
assert_equals "with one full check of its files" "$(log_count 'api asset ')" 2
assert_absent "nothing is uploaded" "$(gh_log)" 'release upload'
must_pass "status reads the waiting draft" status
assert_contains "and tells the owner to publish it" "$OUT" \
  'next: publish the draft https://github.com/ckm-php/ckm-dev/releases/tag/untagged-0123abcd by hand'
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "the same command waits again and finishes" desktop --release "$FAKE_APP_VERSION"
assert_equals "without a second build" "$(log_count 'workflow run desktop-build.yml')" 1
reset
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1 FAKE_PUBLISHED_OTHER_DEB=1
must_refuse "a published deb that differs from the build artifact" 'differs from the build artifact' \
  desktop --release "$FAKE_APP_VERSION"
assert_equals "stops before the catalog, holding nothing" \
  "$(jstate desktop .phase) $(log_count 'release upload') $(test -e "$state/catalog.owner" && echo held || echo free)" 'drafted 0 free'
must_refuse "and so does the next run" 'differs from the build artifact' desktop --release "$FAKE_APP_VERSION"
must_refuse "--restart is refused once it is published" 'is published; --restart is refused' \
  desktop --release "$FAKE_APP_VERSION" --restart
reset
plant_key
release_ready
export FAKE_DRAFT_SWAP_ON_VIEW=1 FAKE_PUBLISH_AFTER_VIEWS=3
must_refuse "a draft deb replaced during the wait" 'differs from the build artifact' desktop --release "$FAKE_APP_VERSION"
assert_contains "is checked again in full" "$OUT" 'changed since they were checked; checking them again'
reset
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1 FAKE_PUBLISH_TAG_AT=$OLD_COMMIT
must_refuse "a published tag at another commit" "its tag points at $OLD_COMMIT, not the build commit $HEAD_A" \
  desktop --release "$FAKE_APP_VERSION"
# Neither GitHub's latest release nor the immutable flag stops the job; both
# are reported.
reset
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1 FAKE_NOT_LATEST=1 FAKE_APP_MUTABLE=1
must_pass "a release that is not the latest, or not immutable" desktop --release "$FAKE_APP_VERSION"
assert_contains "names the latest release" "$OUT" "GitHub does not show v$FAKE_APP_VERSION as the latest release"
assert_contains "and the immutable flag" "$OUT" "GitHub reports release v$FAKE_APP_VERSION as not immutable"

# --- The draft is checked file by file before the wait.
reset
release_ready
printf '%s\n' "$HEAD_A" >"$FAKE/tags/v$FAKE_APP_VERSION"
desktop_refuses "an existing tag refuses" "a tag v$FAKE_APP_VERSION already exists" --release "$FAKE_APP_VERSION"
assert_absent "before any dispatch" "$(gh_log)" 'workflow run'
reset
release_ready
jq --arg name "$APP_TITLE" '. + [{id: 9, tag_name: "untagged-99", name: $name, draft: true}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
desktop_refuses "a leftover draft of the title refuses" "a release or draft for v$FAKE_APP_VERSION already exists" \
  --release "$FAKE_APP_VERSION"
assert_absent "before any dispatch" "$(gh_log)" 'workflow run'
reset
release_ready
export FAKE_DESKTOP_DRAFT_JOB=skipped
desktop_refuses "a skipped draft job refuses" 'the draft job must be success' --release "$FAKE_APP_VERSION"
for broken in \
  'FAKE_DRAFT_NOT_DRAFT:is not a draft' \
  'FAKE_DRAFT_EXTRA_ASSET:must hold exactly two assets' \
  'FAKE_DRAFT_BAD_SUMS:SHA256SUMS on release' \
  'FAKE_DRAFT_OTHER_DEB:differs from the build artifact' \
  'FAKE_ATTEST_FAIL:does not verify against desktop-build.yml'; do
  reset
  release_ready
  export "${broken%%:*}=1"
  desktop_refuses "${broken%%:*} refuses" "${broken#*:}" --release "$FAKE_APP_VERSION"
  assert_equals "${broken%%:*}: the job holds at the draft check" "$(jstate desktop .phase)" built
done
reset
release_ready
export FAKE_FAIL_WORKFLOWS=desktop-build.yml FAKE_DESKTOP_DRAFT_JOB=failure
desktop_refuses "a failed draft job names the leftover draft" 'delete it by hand' --release "$FAKE_APP_VERSION"
jq --arg name "$APP_TITLE" '. + [{id: 9, tag_name: "untagged-99", name: $name, draft: true}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
unset FAKE_FAIL_WORKFLOWS FAKE_DESKTOP_DRAFT_JOB
desktop_refuses "--retry is refused while a draft is left" "a release or draft for v$FAKE_APP_VERSION already exists" \
  --release "$FAKE_APP_VERSION" --retry
assert_equals "one desktop build" "$(log_count 'workflow run desktop-build.yml')" 1
reset
release_ready
plant_key
must_pass "a test-mode build" desktop
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "a --release job at the same head starts afresh" desktop --release "$FAKE_APP_VERSION"
assert_contains "the test-mode state is archived" "$OUT" 'the last desktop job (./release.sh desktop) is complete'
assert_equals "it built again, in release mode" "$(log_count '-f release=true')" 1
reset
release_ready
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a desktop build still running says to run again" 'still running; run the same command again' desktop
must_refuse "--release does not take over a test-mode build" 'the desktop job was started as ./release.sh desktop' \
  desktop --release "$FAKE_APP_VERSION"
must_refuse "--restart is refused while the build runs" 'is in flight; --restart is refused' \
  desktop --release "$FAKE_APP_VERSION" --restart

# --- Every later catalog keeps the app entry as published: its release is
# downloaded again outside the runtime releases, attested by the app's build
# and passed to the payload build and the assets check.
reset
plant_key
plant_app "$FAKE_APP_VERSION"
app_before=$(jq -c '.app | {version, artifacts}' "$repo/catalog/payload-v1.json")
must_pass "nginx after an app release" nginx
assert_equals "nginx's catalog keeps the app entry" "$(jq -c '.app | {version, artifacts}' "$repo/catalog/payload-v1.json")" "$app_before"
assert_equals "carried with its notes" "$(jq -r '.app.notes' "$repo/catalog/payload-v1.json")" \
  "Test notes for CK Dev $FAKE_APP_VERSION."
assert_absent "its release is not downloaded again" "$(gh_log)" "release download v$FAKE_APP_VERSION"
assert_absent "nor attested" "$(gh_log)" "attest $APP_DEB"
assert_absent "nor passed to the payload build or the assets check" "$(ck_log)" '--app '
must_pass "a re-sign after it" re-sign
assert_contains "the re-sign downloads the app's release again" "$(gh_log)" "release download v$FAKE_APP_VERSION"
assert_contains "and the assets check gets it" "$(ck_log)" "--releases $state/work/catalog-op/releases --app $state/work/catalog-op/app/v$FAKE_APP_VERSION"
assert_equals "keeps the app entry too, at the next sequence" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(jq -c '.app | {version, artifacts}' "$repo/catalog/payload-v1.json")" \
  "4 $app_before"
reset
plant_key
plant_app "$FAKE_APP_VERSION"
jq '.app.artifacts[0].size += 1' "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
publish_payload
must_refuse "a re-sign over a changed app entry is refused" 'the app entry differs from the published catalog' re-sign
assert_absent "nothing is signed" "$(ck_log)" 'sign'
reset
plant_key
plant_app "$FAKE_APP_VERSION"
printf 'repack-publish.yml\n' >"$FAKE/signers/v$FAKE_APP_VERSION"
must_refuse "an app release the app's build did not attest is refused" \
  'does not verify against desktop-build.yml' re-sign

# --- withdraw app signs the next sequence without the app entry; the
# release stays.
reset
plant_key
must_refuse "with no app entry there is nothing to withdraw" 'it offers none' withdraw app "$FAKE_APP_VERSION"
plant_app "$FAKE_APP_VERSION"
must_refuse "restore takes a runtime" 'restore takes a runtime' restore app "$FAKE_APP_VERSION"
must_refuse "--last is not for the app" '--last is for runtimes' withdraw app "$FAKE_APP_VERSION" --last
must_refuse "an app version that is not x.y.z" 'not an app version: 0.3' withdraw app 0.3
must_refuse "a version the catalog does not offer" \
  "CK Dev 0.2.9 is not the app entry of the published catalog (it offers $FAKE_APP_VERSION)" withdraw app 0.2.9
: >"$FAKE/ck.log"
: >"$FAKE/gh.log"
must_pass "withdraw app signs the catalog without the entry" withdraw app "$FAKE_APP_VERSION"
assert_equals "the next sequence, the same runtimes, no app entry" \
  "$(jq -r '"\(.sequence) \(has("app"))"' "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  '3 false nginx-1.30.8-ck1,php-8.5.13-ck1'
assert_contains "the commit names the withdraw" "$(git_log)" "catalog sequence 3 (withdraw app $FAKE_APP_VERSION)"
assert_contains "the report says the apps stop offering it" "$OUT" "Apps stop offering CK Dev $FAKE_APP_VERSION"
assert_absent "with no dated build listed it warns of none" "$OUT" 'the catalog lists dated builds'
assert_absent "the app's release is not downloaded" "$(gh_log)" "release download v$FAKE_APP_VERSION"
assert_absent "and not passed" "$(ck_log)" '--app'
check "its release and tag stay" test -f "$FAKE/tags/v$FAKE_APP_VERSION" -a \
  "$(jq --arg t "v$FAKE_APP_VERSION" '[.[] | select(.tag_name == $t)] | length' "$FAKE/releases.json")" = 1
must_pass "a re-sign after it" re-sign
assert_equals "signs no app entry either" "$(jq -r '"\(.sequence) \(has("app"))"' "$repo/catalog/payload-v1.json")" '4 false'

# --- An app release and another catalog job never prepare the catalog at
# once, and the version commit never moves main under another job's catalog.
reset
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1 FAKE_ASSETS_FAIL=1
must_refuse "an app release stops in its catalog prepare, holding the catalog" 'ck-release assets verify failed' \
  desktop --release "$FAKE_APP_VERSION"
assert_equals "it holds the catalog" "$(jstate desktop .phase) $(cat "$state/catalog.owner")" 'catalog-pinned desktop'
unset FAKE_ASSETS_FAIL
must_refuse "a re-sign waits for it" 'the catalog is busy: job desktop is at phase catalog-pinned' re-sign
must_pass "the app release finishes" desktop --release "$FAKE_APP_VERSION"
must_pass "then the re-sign runs, keeping its entry" re-sign
assert_equals "at the next sequence" "$(jq -r '"\(.sequence) \(.app.version)"' "$repo/catalog/payload-v1.json")" \
  "4 $FAKE_APP_VERSION"
reset
app_at 0.2.0
set_min 1
printf 'Test notes for CK Dev %s.\n' "$FAKE_APP_VERSION" >"$repo/catalog/notes/ck-dev-$FAKE_APP_VERSION.txt"
export FAKE_ASSETS_FAIL=1
must_refuse "php 8.5 stops in its catalog prepare" 'ck-release assets verify failed' php 8.5
unset FAKE_ASSETS_FAIL
must_refuse "the version commit waits for php 8.5's catalog" \
  'job php-8.5 (phase catalog-pinned) has a catalog that is not on main yet' desktop --release "$FAKE_APP_VERSION"
assert_equals "nothing is committed or dispatched for the app" \
  "$(git_count commit) $(log_count 'workflow run desktop-build.yml')" '0 0'

# --- A runtime job and desktop never block each other.
reset
export FAKE_ASSETS_FAIL=1
must_refuse "php 8.5 stops in its catalog prepare, holding the catalog" 'ck-release assets verify failed' php 8.5
unset FAKE_ASSETS_FAIL
must_pass "desktop builds meanwhile" desktop
assert_equals "php 8.5 still waits in its prepare" "$(jstate php-8.5 .phase)" catalog-pinned
assert_equals "the catalog is still php 8.5's" "$(cat "$state/catalog.owner")" php-8.5
reset
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a desktop build in flight" 'still running' desktop
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
plant_key
must_pass "nginx releases while desktop builds" nginx
assert_equals "a desktop build does not hold the push" "$(git_count push)" 1
must_pass "then desktop finishes" desktop
assert_equals "one desktop build" "$(log_count 'workflow run desktop-build.yml')" 1

# --- Withdraw and restore sign the next sequence over the set minus or plus
# one version, never building, publishing or touching a release.
reset
must_refuse "the last PHP of a line needs --last" 'is the last PHP 8.5 version' withdraw php 8.5.13-ck1
must_refuse "a version that is not listed" 'is not in the published catalog' withdraw php 8.5.99-ck1
must_refuse "a malformed version" 'not a php release version: 8.5' withdraw php 8.5
must_refuse "an unknown name" 'not a runtime name: go' withdraw go 1.0.0-ck1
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
move_main "$HEAD_B"
must_pass "status reads a finished catalog-op" status
must_pass "restore php 8.5.13-ck1 puts it back" restore php 8.5.13-ck1
assert_equals "the next sequence, plus that version" \
  "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "4 nginx-1.30.8-ck1,php-8.5.13-ck1,$PHP_TAG"
assert_contains "the restored release attests against php-publish" "$(gh_log)" \
  'attest php-8.5.13-ck1-linux-x86_64.tar.gz ckm-php/ckm-dev/.github/workflows/php-publish.yml'
assert_contains "the commit hint names the restore" "$OUT" 'catalog sequence 4 (restore php 8.5.13-ck1)'
move_main "$HEAD_C"
must_refuse "the last nginx needs --last" 'is the last nginx version' withdraw nginx 1.30.8-ck1
must_pass "a refused operation does not block another" withdraw php 8.5.13-ck1 --last
assert_contains "it archives the refused one" "$OUT" 'stopped at its up-front checks'
assert_equals "a withdraw that was not the last" "$(payload_runtimes)" "nginx-1.30.8-ck1,$PHP_TAG"
move_main "$HEAD_A"
must_pass "with --last the last nginx goes" withdraw nginx 1.30.8-ck1 --last
assert_equals "the set holds no nginx" "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" "6 $PHP_TAG"
assert_equals "the state records --last" "$(jstate catalog-op .last)" true

# --- --last given at a resumed withdraw counts, not only the stored one.
reset
plant_key
export FAKE_ASSETS_FAIL=1
must_refuse "a withdraw stopped at its prepare" 'ck-release assets verify failed' \
  withdraw php 8.5.13-ck1 --last
unset FAKE_ASSETS_FAIL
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
# The desktop build starts first: a prepared payload is a local change, and
# no job starts on a checkout with one.
export FAKE_PENDING_WORKFLOWS=desktop-build.yml CK_RELEASE_MAX_POLLS=2
must_refuse "desktop still building" 'still running' desktop
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
must_refuse "php 8.5 waits for its sign" 'the catalog is not signed yet' php 8.5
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

# --- The commit is made only from exactly the checkout the catalog was
# prepared in. Anything else stops before the commit with the commands to do
# it by hand, and the same command then finishes from what was done by hand.
reset
plant_key
export FAKE_PENDING_WORKFLOWS=catalog-check.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a re-sign waits for its catalog check" 'still running' re-sign
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
export FAKE_GIT_STATUS=' M README.md'
must_refuse "another change in the checkout stops the commit" 'holds other changes than the two catalog files' re-sign
assert_contains "the stop names the change" "$OUT" ' M README.md'
assert_contains "and prints the commit by hand" "$OUT" \
  'git commit -m "chore(catalog): catalog sequence 3 (re-sign)" -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md'
assert_contains "and the push by hand" "$OUT" 'git push origin HEAD:refs/heads/main'
assert_equals "the job waits at its commit, with nothing committed" \
  "$(jstate catalog-op .phase) $(git_count commit)" 'checked 0'
unset FAKE_GIT_STATUS
export FAKE_GIT_BRANCH=topic
must_refuse "a checkout on another branch stops it" 'the checkout is on topic, not main' re-sign
unset FAKE_GIT_BRANCH
export FAKE_GIT_ORIGIN=git@github.com:someone/fork.git
must_refuse "and one whose origin is another repository" \
  "the checkout's origin is git@github.com:someone/fork.git, not ckm-php/ckm-dev" re-sign
unset FAKE_GIT_ORIGIN
export FAKE_GIT_PUSH_URLS=git@github.com:someone/fork.git
must_refuse "and one whose origin pushes to another repository" \
  "the checkout's origin pushes to git@github.com:someone/fork.git, not only ckm-php/ckm-dev" re-sign
export FAKE_GIT_PUSH_URLS=$'git@github.com:ckm-php/ckm-dev.git\ngit@github.com:someone/fork.git'
must_refuse "and one that pushes to a second address as well" \
  "the checkout's origin pushes to git@github.com:ckm-php/ckm-dev.git" re-sign
unset FAKE_GIT_PUSH_URLS
must_pass "status reads the waiting commit" status
assert_contains "and names the command that makes it" "$OUT" \
  'next: run ./release.sh re-sign to commit and push catalog/payload-v1.json, catalog/catalog-v1.json and RELEASES.md (sequence 3)'
(cd "$repo" && git commit --only -m 'chore(catalog): catalog sequence 3 (re-sign)' -- \
  catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md >/dev/null)
by_hand=$(cd "$repo" && git rev-parse HEAD)
(cd "$repo" && git push origin "$by_hand:refs/heads/main")
must_pass "after a commit and push by hand the same command finishes" re-sign
assert_equals "it records main's commit and makes none of its own" \
  "$(jstate catalog-op .phase) $(jstate catalog-op .catalog_push_commit) $(git_count commit) $(git_count push)" \
  "done $by_hand 1 1"

# A commit made before the last command stopped is pushed, not made again.
reset
plant_key
export FAKE_PENDING_WORKFLOWS=catalog-check.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a re-sign waits for its catalog check" 'still running' re-sign
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
(cd "$repo" && git commit --only -m 'chore(catalog): catalog sequence 3 (re-sign)' -- \
  catalog/payload-v1.json catalog/catalog-v1.json >/dev/null)
must_pass "a clean checkout one catalog commit ahead is pushed as it is" re-sign
assert_contains "the commit is found" "$OUT" 'found the catalog commit'
assert_equals "one commit, one push" "$(git_count commit) $(git_count push)" '1 1'

# --- A refused push keeps the commit; the same command pushes it again.
reset
plant_key
export FAKE_PUSH_REJECT=1
must_refuse "a refused push stops after the commit" 'was refused (nothing is ever forced)' re-sign
assert_equals "the job holds its commit" "$(jstate catalog-op .phase)" committed
must_pass "status reads the waiting push" status
assert_contains "and names the commit to push" "$OUT" \
  "next: run ./release.sh re-sign to push catalog commit $(jstate catalog-op .catalog_push_commit) to main"
unset FAKE_PUSH_REJECT
must_pass "the same command pushes it" re-sign
assert_equals "one commit, two attempts at one fast-forward push" \
  "$(git_count commit) $(grep -cE '^push origin [0-9a-f]{40}:refs/heads/main$' "$FAKE/git.log")" '1 2'
assert_equals "main is at the commit" "$(pushed)" "$(jstate catalog-op .catalog_push_commit)"

# --- A job that passed its check before the command pushed for you (a done
# state with no pushed commit): status judges it from the checkout, and its
# own command commits and pushes.
reset
plant_key
export FAKE_PENDING_WORKFLOWS=catalog-check.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a php job waits for its catalog check" 'still running' php 8.5
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
jq '.phase = "done"' "$state/jobs/php-8.5.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/php-8.5.json"
must_pass "status reads the older state" status
assert_contains "it names the command that commits and pushes" "$OUT" \
  'next: run ./release.sh php 8.5 to commit and push catalog/payload-v1.json, catalog/catalog-v1.json and RELEASES.md (sequence 3)'
must_pass "that command commits and pushes" php 8.5
assert_contains "and says why" "$OUT" 'it commits and pushes the two catalog files and RELEASES.md now'
assert_equals "one commit, one push" "$(git_count commit) $(git_count push)" '1 1'
jq 'del(.catalog_push_commit)' "$state/jobs/php-8.5.json" >"$work/job.json"
mv "$work/job.json" "$state/jobs/php-8.5.json"
must_pass "status reads an older state whose catalog is on main" status
assert_contains "it has nothing to do" "$OUT" "next: nothing to do; sequence 3 is on main at $(pushed)"
assert_absent "and no commit line" "$OUT" 'commit and push'

# --- Several runtime jobs in one command: the up-front checks, builds and
# publishes of all at one head first, then each catalog step in turn.
reset
plant_key
must_pass "three runtime jobs in one command" valkey mailpit composer
assert_contains "it ends with the summary" "$OUT" 'BATCH DONE: valkey mailpit composer'
line_of() { # <first|last> <fixed string> -> its line number in the gh log
  if [[ $1 == first ]]; then
    grep -nF -- "$2" "$FAKE/gh.log" | head -n 1 | cut -d: -f1
  else
    grep -nF -- "$2" "$FAKE/gh.log" | tail -n 1 | cut -d: -f1
  fi
}
check "every build is dispatched before any publish" \
  test "$(line_of last 'build.yml -R')" -lt "$(line_of first 'publish.yml -R')"
check "every publish is done before any catalog upload" \
  test "$(line_of last 'publish.yml -R')" -lt "$(line_of first 'release upload')"
assert_equals "every build ran at the one head" \
  "$(jq -r '[.[] | select(.workflow | endswith("-build.yml")) | .headSha] | unique | join(" ")' "$FAKE/runs.json")" "$HEAD_A"
assert_equals "one build and one publish each" \
  "$(log_count 'workflow run valkey-build.yml') $(log_count 'repack-build.yml -R ckm-php/ckm-dev --ref main -f name=mailpit') $(log_count 'repack-build.yml -R ckm-php/ckm-dev --ref main -f name=composer') $(log_count 'workflow run valkey-publish.yml') $(log_count 'workflow run repack-publish.yml')" \
  '1 1 1 1 2'
assert_equals "three catalog commits in turn, each pushed" \
  "$(grep '^commit ' "$FAKE/git.log" | sed -E 's/.*catalog sequence ([0-9]+) \(([a-z]+) .*/\1 \2/' | paste -sd ,) $(git_count push)" \
  '3 valkey,4 mailpit,5 composer 3'
assert_equals "main's catalog holds all three" "$(payload_runtimes)" \
  "$COMPOSER_TAG,$MAILPIT_TAG,nginx-1.30.8-ck1,php-8.5.13-ck1,$VALKEY_TAG"
assert_equals "every job is done" "$(jstate valkey .phase) $(jstate mailpit .phase) $(jstate composer .phase)" 'done done done'
dispatches=$(grep -c '^workflow run' "$FAKE/gh.log")
must_pass "the same command again" valkey mailpit composer
assert_contains "skips the released jobs" "$OUT" "$MAILPIT_TAG is already released"
assert_equals "and dispatches or commits nothing" "$(grep -c '^workflow run' "$FAKE/gh.log") $(git_count commit)" "$dispatches 3"
must_pass "status after the batch" status
assert_contains "names each job's commit on main" "$OUT" \
  "next: nothing to do; sequence 5 is on main at $(jstate composer .catalog_push_commit)"
assert_absent "and no commit line" "$OUT" 'commit and push'

# A job released on its own is skipped by a later several-job command.
reset
plant_key
must_pass "valkey on its own" valkey
must_pass "then a command naming valkey and mailpit" valkey mailpit
assert_contains "skips valkey" "$OUT" "$VALKEY_TAG is already released"
assert_equals "each was built once" \
  "$(log_count 'workflow run valkey-build.yml') $(log_count 'repack-build.yml -R ckm-php/ckm-dev --ref main -f name=mailpit')" '1 1'
assert_equals "mailpit took the next sequence" "$(jq -r .sequence "$repo/catalog/payload-v1.json")" 4

# A failed catalog step stops the command there; the same command resumes.
reset
must_refuse "without the key the command stops at the first catalog step" \
  'BATCH STOPPED: valkey failed in its catalog step' valkey mailpit
assert_contains "it names what is left" "$OUT" 'left:     mailpit (published, each waiting for its catalog step)'
assert_contains "and the command that resumes" "$OUT" 'run the same command again; each job resumes where it stopped: ./release.sh valkey mailpit'
assert_equals "valkey waits at its sign, mailpit is published" "$(jstate valkey .phase) $(jstate mailpit .phase)" \
  'catalog-prepared published'
assert_equals "nothing is uploaded or committed" "$(log_count 'release upload') $(git_count commit)" '0 0'
plant_key
must_pass "the same command resumes and finishes" valkey mailpit
assert_equals "nothing is built or published twice" \
  "$(log_count 'workflow run valkey-build.yml') $(log_count 'workflow run valkey-publish.yml') $(log_count 'workflow run repack-publish.yml')" \
  '1 1 1'
assert_equals "two commits, two pushes" "$(git_count commit) $(git_count push)" '2 2'

# A job failing its up-front checks stops the command before any build.
reset
rm "$repo/catalog/notes/$MAILPIT_TAG.txt"
must_refuse "a missing notes file stops the command in the check pass" \
  'BATCH STOPPED: mailpit failed in the check pass' valkey mailpit composer
assert_contains "it names what is not checked yet" "$OUT" 'not yet:  composer'
assert_absent "no build is dispatched" "$(gh_log)" 'workflow run'

# PHP takes its line; the single-job options stay single.
reset
plant_key
must_pass "php 8.5 and nginx in one command" php 8.5 nginx
assert_equals "both are in main's catalog" "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "4 nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1,$PHP_TAG"
must_refuse "--retry goes with one job" '--retry goes with one job at a time' valkey mailpit --retry
must_refuse "a job named twice is refused" 'job valkey is named twice' valkey mailpit valkey
must_refuse "php needs its line" 'php takes its line' valkey php mailpit
must_refuse "the pass option is not the owner's" 'not an option of a several-job command: --batch=catalog' \
  valkey mailpit --batch=catalog

# --- A push's CI run may take a while to be listed: the wait is bounded.
reset
export FAKE_CI_LATE=2
must_pass "a CI run listed late is waited for" php 8.5 --build-only
assert_contains "the wait is noted" "$OUT" "waiting for the CI run on main for $HEAD_A to start"
reset
export FAKE_CI_NONE=1 CK_RELEASE_MAX_POLLS=2
must_refuse "a CI run that never shows up stops the job" "no CI run on main for $HEAD_A after 10 minutes" php 8.5
assert_equals "it stays at its up-front checks" "$(jstate php-8.5 .phase)" new
assert_absent "and dispatches nothing" "$(gh_log)" 'workflow run'

# --- A failed first CI attempt is re-run once, by the command itself.
reset
export FAKE_CI_CONCLUSION=failure FAKE_CI_RERUN_CONCLUSION=success FAKE_CI_RERUN_LAG=1
must_pass "a failed CI run is re-run once and the release goes on" php 8.5 --build-only
assert_contains "the re-run is noted" "$OUT" 'CI run 9000 failed; re-running its failed jobs once'
assert_equals "its failed jobs are re-run once" "$(log_count 'run rerun 9000 --failed')" 1
assert_equals "and the build is at the head" "$(jstate php-8.5 .build_commit)" "$HEAD_A"
reset
export FAKE_CI_CONCLUSION=failure
must_refuse "a failed re-run stops the job" "CI run 9000 at $HEAD_A ended with failure" php 8.5
assert_equals "after one re-run, with nothing dispatched" \
  "$(log_count 'run rerun') $(log_count 'workflow run')" '1 0'
reset
export FAKE_CI_CONCLUSION=failure FAKE_CI_RERUN_REFUSED=1
must_refuse "a refused re-run stops the job" 'cannot re-run the failed jobs of CI run 9000' php 8.5

# --- ci.yml's push trigger ignores exactly the paths release.sh counts as
# catalog-only, and release.sh carries no version pattern of its own.
ci_yml_ignored=$(awk '
  /^  push:$/ { push = 1; next }
  push && /^  [^ ]/ { push = 0 }
  push && /^    paths-ignore:$/ { list = 1; next }
  list && /^      - / { sub(/^      - /, ""); print; next }
  list { list = 0 }' "$REPO_ROOT/.github/workflows/ci.yml" | LC_ALL=C sort | paste -sd ' ')
ci_sh_ignored=$(sed -nE "s/^CI_IGNORED='(.*)'$/\1/p" "$REPO_ROOT/release.sh" | tr ' ' '\n' | LC_ALL=C sort | paste -sd ' ')
assert_equals "ci.yml's push trigger ignores exactly CI_IGNORED" "$ci_yml_ignored" "$ci_sh_ignored"
assert_equals "and that is the two catalog files and RELEASES.md" "$ci_sh_ignored" \
  'RELEASES.md catalog/catalog-v1.json catalog/payload-v1.json'
assert_equals "release.sh holds no ck<N> or %-ck pattern of its own" \
  "$(grep -nE 'ck\[1-9\]|ck\[1234|%-ck' "$REPO_ROOT/release.sh" || true)" ''

# --- The CI rule: a run on any commit from main's head down to the nearest
# commit that changed anything but the catalog files speaks for the head.
CODE_X=4444444444444444444444444444444444444444
CAT_Y=5555555555555555555555555555555555555555
VER_V=6666666666666666666666666666666666666666
CATALOG_FILES=$'RELEASES.md\ncatalog/catalog-v1.json\ncatalog/payload-v1.json'
git_record() { # <commit> <parent> <files, one per line>
  printf '%s\n' "$2" >"$FAKE/git/$1.parent"
  printf '%s\n' "$3" >"$FAKE/git/$1.files"
}
reset
git_record "$CAT_Y" "$HEAD_A" "$CATALOG_FILES"
move_main "$CAT_Y"
must_pass "a job started on a catalog commit takes the CI run below it" php 8.5 --build-only
assert_contains "and says which run speaks for the head" "$OUT" \
  "main's head $CAT_Y changed only the catalog files since $HEAD_A; CI run 9000 there speaks for it"
assert_absent "without waiting for a run on the head" "$OUT" 'waiting for the CI run'
assert_equals "the build is at the head" "$(jstate php-8.5 .build_commit)" "$CAT_Y"
reset
git_record "$CODE_X" "$HEAD_A" 'README.md'
git_record "$CAT_Y" "$CODE_X" "$CATALOG_FILES"
move_main "$CAT_Y"
export FAKE_CI_AT=$CAT_Y
must_pass "a catalog commit pushed together with code is checked by the run on itself" php 8.5 --build-only
assert_absent "with no other run speaking for it" "$OUT" 'speaks for it'
reset
git_record "$CAT_Y" "$HEAD_A" "$CATALOG_FILES"
move_main "$CAT_Y"
export FAKE_CI_CONCLUSION=failure
must_refuse "a failed run below a catalog commit stops the job" "CI run 9000 at $HEAD_A ended with failure" php 8.5
assert_equals "at its up-front checks, with nothing dispatched" "$(jstate php-8.5 .phase) $(log_count 'workflow run')" 'new 0'
reset
git_record "$CODE_X" "$HEAD_A" 'README.md'
git_record "$CAT_Y" "$CODE_X" "$CATALOG_FILES"
move_main "$CAT_Y"
export FAKE_CI_AT=$HEAD_A CK_RELEASE_MAX_POLLS=2
must_refuse "a run on a commit outside the chain is not taken" "no CI run on main for $CAT_Y" php 8.5
reset
git_record "$VER_V" "$HEAD_A" $'Cargo.toml\nCargo.lock\ncrates/ck-core/src/catalog/trust.rs'
git_record "$CAT_Y" "$VER_V" "$CATALOG_FILES"
move_main "$CAT_Y"
export FAKE_CI_AT=$HEAD_A CK_RELEASE_MAX_POLLS=2
must_refuse "a version commit ends the chain" "no CI run on main for $CAT_Y" php 8.5
unset FAKE_CI_AT CK_RELEASE_MAX_POLLS
must_pass "the run on the version commit speaks for the catalog commit above it" php 8.5 --build-only
assert_contains "and is named" "$OUT" "changed only the catalog files since $VER_V"
reset
git_record "$CAT_Y" "$HEAD_A" 'catalog/catalog-v1.json RELEASES.md'
move_main "$CAT_Y"
export FAKE_CI_AT=$HEAD_A CK_RELEASE_MAX_POLLS=2
must_refuse "a path that only contains ignored paths ends the chain" "no CI run on main for $CAT_Y" php 8.5
unset FAKE_CI_AT CK_RELEASE_MAX_POLLS

# --- --full measures every release again, is stored, and is refused once
# the catalog is prepared and in a several-job command.
reset
plant_key
must_pass "--full runs php 8.5 to the checked catalog" php 8.5 --full
assert_equals "it downloads the whole set" "$(grep '^release download' "$FAKE/gh.log" | LC_ALL=C sort -u | paste -sd ,)" \
  "release download nginx-1.30.8-ck1,release download php-8.5.13-ck1,release download $PHP_TAG"
assert_equals "and attests every archive" "$(log_count 'attest ')" 5
assert_absent "it passes no base" "$(ck_log)" '--base'
assert_contains "and the sequence itself" "$(ck_log)" '--sequence 3'
assert_equals "the state holds it" "$(jstate php-8.5 .full)" true
reset
plant_key
export FAKE_ASSETS_FAIL=1
must_refuse "a plain php 8.5 stops at its prepare" 'ck-release assets verify failed' php 8.5
must_refuse "--full is taken at catalog-pinned" 'ck-release assets verify failed' php 8.5 --full
unset FAKE_ASSETS_FAIL
must_pass "the same command without --full stays full" php 8.5
assert_equals "the last payload build passed no base" \
  "$(grep '^payload build' "$FAKE/ck.log" | tail -n 1 | grep -c -- '--base' || true)" 0
reset
must_refuse "without a key php 8.5 waits at its sign" 'the catalog is not signed yet' php 8.5
must_refuse "--full is refused once the payload is prepared" \
  '--full: php-8.5 has prepared its catalog already (phase catalog-prepared); run ./release.sh re-sign for a full check' \
  php 8.5 --full
must_refuse "--full is refused in a several-job command" '--full goes with one job at a time' valkey mailpit --full
must_refuse "--full is refused for a test-mode desktop build" 'a test-mode build signs no catalog' desktop --full

# --- A re-sign always measures the whole set; withdraw and withdraw app
# download nothing and drop their entry from the base; a restore downloads
# only its own tag.
reset
plant_key
must_pass "a re-sign" re-sign
assert_absent "passes no base" "$(ck_log)" '--base'
reset
plant_key
jq --arg tag "$PHP_TAG" '. + [{id: 3, tag_name: $tag, name: "PHP 8.5.14-ck1", draft: false}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
printf '%s\n' "$OLD_COMMIT" >"$FAKE/tags/$PHP_TAG"
jq --argjson entry "$(fake_entry "$PHP_TAG")" '.runtimes += [$entry]' \
  "$repo/catalog/payload-v1.json" >"$FAKE/p.json"
mv "$FAKE/p.json" "$repo/catalog/payload-v1.json"
publish_payload
must_pass "withdraw php 8.5.13-ck1" withdraw php 8.5.13-ck1
assert_contains "passes the tag as --drop" "$(ck_log)" '--drop php-8.5.13-ck1'
assert_equals "and downloads no release" "$(log_count 'release download')" 0
: >"$FAKE/gh.log"
: >"$FAKE/ck.log"
move_main "$HEAD_B"
must_pass "restore php 8.5.13-ck1" restore php 8.5.13-ck1
assert_equals "downloads only the restored tag" "$(grep '^release download' "$FAKE/gh.log" | paste -sd ,)" \
  'release download php-8.5.13-ck1'
assert_contains "checks only that the catalog can take it" "$(ck_log)" 'version check php 8.5.13-ck1 --restore'
reset
plant_key
plant_app "$FAKE_APP_VERSION"
must_pass "withdraw app" withdraw app "$FAKE_APP_VERSION"
assert_contains "passes --drop-app" "$(ck_log)" '--drop-app'
assert_equals "and downloads no release" "$(log_count 'release download')" 0

# --- The version preview: a version that is not newer, or a dated build the
# catalog is not ready for, is refused before any dispatch; the dated one
# again at the pin, before the catalog marker, so the app release can go
# first.
reset
export FAKE_VERSION_STALE=1
must_refuse "a version that is not newer is refused before any dispatch" \
  "php ${PHP_TAG#php-} cannot be released yet (see above); for a version that is not newer, set the next one (ck-release version next php 8.5)" \
  php 8.5
assert_contains "naming ck-release's reason" "$OUT" 'is not newer than'
assert_equals "nothing is dispatched" "$(jstate php-8.5 .phase) $(log_count 'workflow run')" 'new 0'
unset FAKE_VERSION_STALE
NGINX_TAG_PLAIN=$NGINX_TAG
export NGINX_TAG='nginx-1.31.0-20261227-01'
reset
export FAKE_DATED_EARLY=1
must_refuse "a dated nginx the catalog is not ready for is refused before any dispatch" \
  'nginx 1.31.0-20261227-01 is a dated build, and the catalog does not offer app 1.0.0 or newer yet' nginx
assert_equals "nothing is dispatched" "$(log_count 'workflow run')" 0
unset FAKE_DATED_EARLY
must_pass "while the catalog is ready it builds" nginx --build-only
export FAKE_DATED_EARLY=1
must_refuse "a catalog no longer ready stops it at the pin" \
  "$NGINX_TAG is published, but the catalog cannot take it yet (see above)" nginx
assert_equals "it stays published, holding no marker" \
  "$(jstate nginx .phase) $(test -e "$state/catalog.owner" && echo held || echo free)" 'published free'
plant_key
release_ready
export FAKE_PUBLISH_AFTER_VIEWS=1
must_pass "the app release goes first" desktop --release "$FAKE_APP_VERSION"
unset FAKE_DATED_EARLY FAKE_PUBLISH_AFTER_VIEWS
must_pass "then the dated nginx finishes" nginx
assert_equals "the catalog holds it beside the app" \
  "$(jq -r '"\(.app.version) \([.runtimes[] | "\(.name)-\(.version)"] | sort | join(","))"' "$repo/catalog/payload-v1.json")" \
  "$FAKE_APP_VERSION nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1"

# --- Dated builds run end to end, and withdraw takes one.
PHP_TAG_PLAIN=$PHP_TAG
PHP_VERSIONS_PLAIN=$FAKE_PHP_VERSIONS
export PHP_TAG='php-8.5.14-20261227-01'
export FAKE_PHP_VERSIONS="8.5=${PHP_TAG#php-} 8.4=${PHP84_TAG#php-} 8.3=8.3.38-ck1"
reset
plant_key
must_pass "a dated php release runs end to end" php 8.5
must_pass "and a dated nginx release" nginx
assert_equals "both are in main's catalog" "$(jq -r .sequence "$repo/catalog/payload-v1.json") $(payload_runtimes)" \
  "4 nginx-1.30.8-ck1,$NGINX_TAG,php-8.5.13-ck1,$PHP_TAG"
must_pass "withdraw takes a dated version" withdraw nginx "${NGINX_TAG#nginx-}"
assert_equals "the dated nginx is gone" "$(payload_runtimes)" "nginx-1.30.8-ck1,php-8.5.13-ck1,$PHP_TAG"
plant_app "$FAKE_APP_VERSION"
must_pass "withdraw app goes ahead while a dated build is listed" withdraw app "$FAKE_APP_VERSION"
assert_contains "with a warning that names it" "$OUT" \
  "warning: the catalog lists dated builds ($PHP_TAG). Without an app entry, apps older than 1.0.0 get no update offer"
export PHP_TAG=$PHP_TAG_PLAIN NGINX_TAG=$NGINX_TAG_PLAIN FAKE_PHP_VERSIONS=$PHP_VERSIONS_PLAIN

# --- RELEASES.md: every published release, with its date, status and link,
# committed with the two catalog files.
reset
plant_key
plant_app "$FAKE_APP_VERSION"
jq '. + [
  {id: 20, tag_name: "catalog-v1", name: "Catalog", draft: false, published_at: "2026-11-01T00:00:00Z"},
  {id: 21, tag_name: "php-8.5.99-ck1", name: "PHP 8.5.99-ck1", draft: true},
  {id: 22, tag_name: "nginx-1.31.1-ck1", name: "Nginx 1.31.1-ck1", draft: false, published_at: "2026-12-26T10:00:00Z"},
  {id: 23, tag_name: "v0.2.0", name: "CK Dev 0.2.0", draft: false, published_at: "2026-12-10T10:00:00Z"},
  {id: 24, tag_name: "v0.4.0", name: "CK Dev 0.4.0", draft: false, published_at: "2026-12-24T10:00:00Z"}]' \
  "$FAKE/releases.json" >"$FAKE/r.json"
mv "$FAKE/r.json" "$FAKE/releases.json"
# An earlier catalog offered app 0.4.0; the served one offers the planted one.
jq -n '{schema: 1, sequence: 1, expires: "2027-01-01T00:00:00Z", runtimes: [], app: {version: "0.4.0"}}' >"$work/older.json"
jq -n --arg payload "$(jq -r -Rs @base64 <"$work/older.json")" \
  '{format: 1, key_id: "selftest", payload: $payload, signature: "selftest"}' >"$work/older-envelope.json"
commit_history "$work/older-envelope.json" >/dev/null
must_pass "withdraw the last php writes RELEASES.md" withdraw php 8.5.13-ck1 --last
link() { printf '[%s](https://github.com/ckm-php/ckm-dev/releases/tag/%s)' "$1" "$1"; }
expected_md="# Releases

Every published release of CK Dev and its runtimes. \`release.sh\` rewrites this file in each catalog commit; do not edit it.

Catalog sequence 3.

## CK Dev

| Version | Released | Status | Release |
|---|---|---|---|
| 0.4.0 | 2026-12-24 | withdrawn | $(link v0.4.0) |
| 0.3.0 | 2026-12-20 | offered in the app | $(link v0.3.0) |
| 0.2.0 | 2026-12-10 | | $(link v0.2.0) |

## PHP

| Version | Released | Status | Release |
|---|---|---|---|
| 8.5.13-ck1 | 2026-12-01 | withdrawn | $(link php-8.5.13-ck1) |

## Nginx

| Version | Released | Status | Release |
|---|---|---|---|
| 1.31.1-ck1 | 2026-12-26 | not in the catalog | $(link nginx-1.31.1-ck1) |
| 1.30.8-ck1 | 2026-12-02 | in the catalog | $(link nginx-1.30.8-ck1) |"
assert_equals "RELEASES.md lists each product's releases, newest first, drafts and other tags left out" \
  "$(cat "$repo/RELEASES.md")" "$expected_md"
push_sha=$(jstate catalog-op .catalog_push_commit)
assert_equals "the catalog commit holds the three files" "$(LC_ALL=C sort "$FAKE/git/$push_sha.files" | paste -sd ' ')" \
  'RELEASES.md catalog/catalog-v1.json catalog/payload-v1.json'
check "and the committed RELEASES.md is the one written" cmp -s "$repo/RELEASES.md" "$FAKE/tree/RELEASES.md"

# An untracked RELEASES.md stops before the commit; a three-file commit made
# by hand is found and pushed as it is.
reset
plant_key
export FAKE_PENDING_WORKFLOWS=catalog-check.yml CK_RELEASE_MAX_POLLS=2
must_refuse "a re-sign waits for its catalog check" 'still running' re-sign
unset FAKE_PENDING_WORKFLOWS CK_RELEASE_MAX_POLLS
export FAKE_GIT_STATUS='?? RELEASES.md'
must_refuse "an untracked RELEASES.md stops before the commit" 'RELEASES.md is not a tracked, modified file' re-sign
assert_contains "with the commit by hand" "$OUT" \
  'git commit -m "chore(catalog): catalog sequence 3 (re-sign)" -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md'
assert_equals "nothing is committed" "$(git_count commit)" 0
unset FAKE_GIT_STATUS
(cd "$repo" && git commit --only -m 'chore(catalog): catalog sequence 3 (re-sign)' -- \
  catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md >/dev/null)
must_pass "a three-file catalog commit is found and pushed as it is" re-sign
assert_contains "the commit is found" "$OUT" 'found the catalog commit'
assert_equals "one commit, one push" "$(git_count commit) $(git_count push)" '1 1'

if [[ -s $FORBIDDEN_LOG ]]; then
  bad "release.sh made a forbidden git call:
$(forbidden)"
fi

if [[ $fail_count != 0 ]]; then
  printf 'release-selftest: %s check(s) failed, %s passed\n' "$fail_count" "$ok_count" >&2
  exit 1
fi
printf 'release-selftest: %s checks passed\n' "$ok_count"
