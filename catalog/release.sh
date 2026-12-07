#!/usr/bin/env bash
# Local release conductor for the signed catalog.
#
# One repeatable command drives every safe phase and waits at each human
# gate. It runs a PHP, Nginx or MySQL release, or a re-sign, from a clean
# CI run to a checked catalog: with no UI approval (D27), one `auto` goes
# from the build dispatch through the publish to the sign block, waits for
# the offline sign, and continues to the green catalog check on its own.
# It never signs, uploads, writes Git history, or runs the app.
set -euo pipefail
IFS=$'\n\t'

REPO='ckm-php/ckm-dev'
CI_WORKFLOW='ci.yml'
CATALOG_WORKFLOW='catalog-check.yml'
CATALOG_TAG='catalog-v1'
PHP_BUILD_WORKFLOW='php-build.yml'
PHP_PUBLISH_WORKFLOW='php-publish.yml'
NGINX_BUILD_WORKFLOW='nginx-build.yml'
NGINX_PUBLISH_WORKFLOW='nginx-publish.yml'
MYSQL_BUILD_WORKFLOW='mysql-build.yml'
MYSQL_PUBLISH_WORKFLOW='mysql-publish.yml'
PHP_LINES_DEFAULT='8.5'
PHP_OSES='linux macos'
MAX_CANDIDATE_AGE_DAYS=7

STATE_DIR="${CK_RELEASE_STATE_DIR:-$HOME/ck-release-work}"
STATE_FILE="$STATE_DIR/release-state.json"
CANDIDATE_DIR="$STATE_DIR/candidate"
RELEASES_DIR="$STATE_DIR/releases"
POLL_SECONDS="${CK_RELEASE_POLL_SECONDS:-15}"
MAX_POLLS="${CK_RELEASE_MAX_POLLS:-240}"

die() {
  printf 'release: error: %s\n' "$*" >&2
  exit 1
}

note() {
  printf '%s\n' "$*"
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing command: $1"
}

now() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

parse_date() {
  if date -u -d "$1" +%s >/dev/null 2>&1; then
    date -u -d "$1" +%s
  else
    date -u -j -f '%Y-%m-%dT%H:%M:%SZ' "$1" +%s
  fi
}

expiry_90_days() {
  if date -u -d '+90 days' +%Y-%m-%dT00:00:00Z >/dev/null 2>&1; then
    date -u -d '+90 days' +%Y-%m-%dT00:00:00Z
  else
    date -u -v+90d +%Y-%m-%dT00:00:00Z
  fi
}

current_head() {
  local head
  head=$(gh api "repos/$REPO/commits/main" --jq '.sha')
  [[ $head =~ ^[0-9a-f]{40}$ ]] || die "main head is not a 40-hex commit: $head"
  printf '%s\n' "$head"
}

state_init() {
  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR" 2>/dev/null || true
  if [[ -f $STATE_FILE ]]; then
    local version
    version=$(jq -r '.version // 0' "$STATE_FILE" 2>/dev/null || printf '0')
    if [[ $version == 2 ]]; then
      return 0
    fi
    # An old-conductor state file cannot be read safely, so it archives
    # itself and a fresh one takes its place (D27: no manual removal).
    archive_state "the state file is from an older conductor (version ${version})"
  fi
  local head
  head=$(current_head)
  jq -n \
    --arg head "$head" \
    --arg candidate "$CANDIDATE_DIR" \
    --arg now "$(now)" \
    '{
      version: 2,
      head: $head,
      component: "",
      phase: "new",
      created_at: $now,
      updated_at: $now,
      probe_run_id: "",
      clean_run_id: "",
      clean_commit: "",
      clean_created_at: "",
      scope_lines: "",
      scope_oses: "",
      candidate_dir: $candidate,
      tag: "",
      hashes: "",
      publish_run_id: "",
      published: "false",
      catalog_prepared: "false",
      catalog_run_id: "",
      expiry: "",
      base_sequence: "",
      target_sequence: "",
      summary: ""
    }' >"$STATE_FILE"
  chmod 600 "$STATE_FILE" 2>/dev/null || true
}

require_state() {
  need jq
  state_init
  drop_stale_plan
}

# (D27) A recorded plan whose head has moved, and which never dispatched
# anything, is a dead plan — most often a run that stopped at a red gate
# while the fixes were being pushed. Exactly that shape archives itself,
# and the caller continues with the fresh state [`state_init`] just wrote,
# so the normal loop (fix, push, run again) never needs a manual removal.
# Every other shape passes through untouched: a completed release's state
# is archived by its own path, and anything that may be in flight still
# meets the head guard at [`require_head_unchanged`].
drop_stale_plan() {
  [[ -f $STATE_FILE ]] || return 0
  local head state_head phase probe_run clean_run publish_run catalog_run
  head=$(current_head)
  state_head=$(field head)
  if [[ $head == "$state_head" ]]; then
    return 0
  fi
  phase=$(field phase)
  probe_run=$(field probe_run_id)
  clean_run=$(field clean_run_id)
  publish_run=$(field publish_run_id)
  catalog_run=$(field catalog_run_id)
  if [[ $phase == "new" && -z $probe_run && -z $clean_run && -z $publish_run && -z $catalog_run ]]; then
    archive_state "the interrupted plan for $state_head was never dispatched; main has moved to $head"
    state_init
  fi
  return 0
}

field() {
  jq -r --arg key "$1" '.[$key] // ""' "$STATE_FILE"
}

set_field() {
  local tmp
  tmp=$(mktemp "$STATE_DIR/.release-state.XXXXXX")
  jq --arg key "$1" --arg value "$2" --arg at "$(now)" \
    '.[$key] = $value | .updated_at = $at' "$STATE_FILE" >"$tmp"
  mv "$tmp" "$STATE_FILE"
  chmod 600 "$STATE_FILE" 2>/dev/null || true
}

require_head_unchanged() {
  local head state_head
  head=$(current_head)
  state_head=$(field head)
  [[ $head == "$state_head" ]] || die "main head changed from $state_head to $head; state is stale"
  printf '%s\n' "$head"
}

# A completed release whose data-only commit has moved main forward: the
# state file archives itself and the next release starts fresh (D27: no
# manual state removal). Called with the state file present; leaves a fresh
# one behind.
archive_state() { # <reason>
  local backup
  need jq
  backup="$STATE_FILE.bak-$(date -u +%Y%m%dT%H%M%SZ)"
  mv "$STATE_FILE" "$backup" || die "cannot archive the state file to $backup"
  note "release: $1; archived the old state to $(basename "$backup") and started fresh"
}

# The recorded candidate must exist, be the state's own head, match its
# component's scope and be fresh. `clean-ready` is reached only after the
# build finished and its release set was verified, so a tag and hashes exist.
require_clean() {
  local phase age created component
  phase=$(field phase)
  case "$phase" in
    clean-ready|publish-dispatched|published|catalog-prepared|catalog-checked) ;;
    *) die "no clean candidate recorded (phase: ${phase:-none})" ;;
  esac
  component=$(field component)
  [[ $(field clean_commit) == $(field head) ]] || die "clean candidate is not at the state's main head"
  case "$component" in
    php)
      [[ $(field scope_lines) =~ ^[0-9]+\.[0-9]+$ ]] || die "candidate has no PHP line scope"
      [[ $(field scope_oses) == "$PHP_OSES" ]] || die "candidate OSes are not $PHP_OSES"
      ;;
    nginx) ;;
    mysql) ;;
    *) die "unknown component: ${component:-none}" ;;
  esac
  created=$(field clean_created_at)
  [[ -n $created ]] || die "candidate has no creation time"
  age=$(( $(date +%s) - $(parse_date "$created") ))
  (( age <= MAX_CANDIDATE_AGE_DAYS * 86400 )) || die "clean candidate is older than $MAX_CANDIDATE_AGE_DAYS days"
}

run_status() {
  gh run view "$1" -R "$REPO" --json status,conclusion,headSha \
    --jq '[.status, (.conclusion // "-"), .headSha] | @tsv'
}

# Waits for a run at the recorded commit. The head-sha check keeps a
# competing dispatch of the same workflow from being mistaken for ours; a
# run dispatched seconds ago reports no head SHA yet, and "not known yet"
# is never a mismatch — the poll deadline still bounds the wait.
wait_run() {
  local id=$1 label=$2 expect=${3:-} polls=0 status conclusion sha line
  while :; do
    line=$(run_status "$id")
    IFS=$'\t' read -r status conclusion sha <<<"$line"
    if [[ -n $expect && -n $sha && $sha != "$expect" ]]; then
      die "$label run $id is at $sha, not the recorded commit $expect"
    fi
    note "$label run $id: $status ${conclusion}"
    if [[ $status == completed ]]; then
      [[ $conclusion == success ]] || die "$label run $id ended with $conclusion"
      return 0
    fi
    polls=$((polls + 1))
    (( polls < MAX_POLLS )) || die "timed out waiting for $label run $id; run auto again later"
    sleep "$POLL_SECONDS"
  done
}

latest_dispatch_run() {
  gh run list -R "$REPO" --workflow "$1" --event workflow_dispatch -L 1 \
    --json databaseId --jq '.[0].databaseId // ""'
}

catalog_exists() {
  local assets
  assets=$(gh release view "$CATALOG_TAG" -R "$REPO" --json assets \
    --jq '[.assets[].name] | join(" ")')
  [[ " $assets " == *" catalog-v1.json "* ]]
}

# Dispatches a workflow and returns the new run's id: the fake-free way to
# tell a fresh dispatch from an older run of the same workflow.
dispatch() {
  local workflow=$1 previous id='' tries=0
  shift
  previous=$(latest_dispatch_run "$workflow")
  gh workflow run "$workflow" -R "$REPO" "$@" >&2
  while :; do
    id=$(latest_dispatch_run "$workflow")
    if [[ -n $id && $id != "$previous" ]]; then
      printf '%s\n' "$id"
      return 0
    fi
    tries=$((tries + 1))
    (( tries < 10 )) || die "could not find a new $workflow run"
    sleep "$POLL_SECONDS"
  done
}

check_ci() {
  local commit=$1 id
  id=$(gh run list -R "$REPO" --workflow "$CI_WORKFLOW" -L 20 \
    --json databaseId,headSha,status,conclusion |
    jq -r --arg commit "$commit" 'map(select(.headSha == $commit)) | first | .databaseId // ""')
  [[ -n $id ]] || die "no CI run found for $commit"
  wait_run "$id" 'CI' "$commit"
}

# Downloads the candidate's release set, checks its SHA256SUMS and records
# the tag and hashes. The artifact name is per component; the Nginx build
# names its release set by run attempt.
verify_artifact() {
  local run_id=$1 component=$2 artifact tag='' hashes dir attempt
  case "$component" in
    php) artifact='release-set' ;;
    nginx|mysql)
      attempt=$(gh api "repos/$REPO/actions/runs/$run_id" --jq '.run_attempt')
      [[ $attempt =~ ^[1-9][0-9]*$ ]] || die "no run attempt for run $run_id"
      artifact="$component-release-set-$attempt"
      ;;
    *) die "unknown component: $component" ;;
  esac
  case "$CANDIDATE_DIR" in
    "$STATE_DIR"/*) ;;
    *) die "unsafe candidate directory: $CANDIDATE_DIR" ;;
  esac
  rm -rf -- "$CANDIDATE_DIR"
  mkdir -p "$CANDIDATE_DIR"
  gh run download "$run_id" -R "$REPO" -n "$artifact" -D "$CANDIDATE_DIR"
  for dir in "$CANDIDATE_DIR"/*; do
    if [[ -d $dir ]]; then
      tag=$(basename "$dir")
    fi
  done
  [[ -n $tag ]] || die "release set is empty"
  (cd "$CANDIDATE_DIR/$tag" && sha256sum -c SHA256SUMS >/dev/null)
  hashes=$(cd "$CANDIDATE_DIR/$tag" && sha256sum ./*.tar.gz)
  [[ -n $hashes ]] || die "no archive hashes recorded"
  set_field tag "$tag"
  set_field hashes "$hashes"
}

# CI at the head, then a clean build dispatch. This stops at the build gate:
# the candidate is verified only once the run has finished.
do_prepare() {
  local commit=${1:-} head phase probe clean component lines
  need gh jq sha256sum
  require_state
  head=$(require_head_unchanged)
  component=$(field component)
  [[ -n $component ]] || die 'no component recorded; start with: catalog/release.sh auto php|nginx|mysql'
  if [[ -n $commit ]]; then
    [[ $commit =~ ^[0-9a-f]{40}$ ]] || die "commit is not 40 lower-case hex characters"
    [[ $commit == "$head" ]] || die "commit is not main's head: $head"
  fi
  phase=$(field phase)
  case "$phase" in
    new) ;;
    build-dispatched|clean-ready|publish-dispatched|published|catalog-prepared|catalog-checked)
      note "a release is already in flight at phase $phase; run: catalog/release.sh auto"
      return 0
      ;;
    *) die "unknown phase: $phase" ;;
  esac

  check_ci "$head"
  if catalog_exists; then
    note 'catalog sequence already present; skipping transport probe'
  else
    probe=$(field probe_run_id)
    if [[ -z $probe ]]; then
      probe=$(dispatch "$CATALOG_WORKFLOW" -f mode=probe)
      set_field probe_run_id "$probe"
    fi
    wait_run "$probe" 'Catalog check probe' "$head"
  fi

  case "$component" in
    php)
      lines=$(field scope_lines)
      clean=$(dispatch "$PHP_BUILD_WORKFLOW" \
        --ref main -f clean=true -f lines="$lines" -f oses="$PHP_OSES")
      ;;
    nginx)
      clean=$(dispatch "$NGINX_BUILD_WORKFLOW" --ref main)
      ;;
    mysql)
      clean=$(dispatch "$MYSQL_BUILD_WORKFLOW" --ref main)
      ;;
    *) die "unknown component: $component" ;;
  esac
  set_field phase 'build-dispatched'
  set_field clean_run_id "$clean"
  set_field clean_commit "$head"
  note "build gate: $component build run $clean dispatched at $head"
  note "waiting for it to finish green..."
}

# Waits for the dispatched build, then verifies the candidate's release set.
# The candidate is ready — tag and hashes recorded — only after this.
do_verify_candidate() {
  local component
  require_state
  require_head_unchanged >/dev/null
  component=$(field component)
  [[ $(field phase) == build-dispatched ]] || die 'no dispatched build to verify'
  wait_run "$(field clean_run_id)" "$component build" "$(field clean_commit)"
  verify_artifact "$(field clean_run_id)" "$component"
  set_field phase 'clean-ready'
  set_field clean_created_at "$(now)"
  note "clean $component candidate ready: run $(field clean_run_id) (tag $(field tag))"
}

publish_preflight() {
  local enabled gate reviewers
  enabled=$(gh api "repos/$REPO/immutable-releases" --jq '.enabled')
  [[ $enabled == true ]] || die 'release immutability is not enabled'
  gate=$(gh variable get RELEASE_GATE -e release -R "$REPO" 2>/dev/null || true)
  [[ $gate == armed ]] || die 'release environment does not hold RELEASE_GATE=armed'
  # D27: publishing runs with no UI approval, so a lingering required
  # reviewer would stall the publish job for its whole timeout. Refuse it
  # with the way out instead. An unreadable environment skips the check:
  # the publish workflow's own gates still guard the release.
  reviewers=$(gh api "repos/$REPO/environments/release" \
    --jq '[.protection_rules[]? | select(.type == "required_reviewers") | .reviewers[]?] | length' \
    2>/dev/null) || reviewers=0
  [[ $reviewers == 0 ]] || die 'the release environment still requires approval (D27 removed it); remove its required reviewer in GitHub Settings > Environments > release, or publishing will stall.'
}

verify_published() {
  local tag draft
  tag=$(field tag)
  [[ -n $tag ]] || die "no release tag recorded"
  draft=$(gh release view "$tag" -R "$REPO" --json isDraft --jq '.isDraft')
  [[ $draft == false ]] || die "release $tag is still a draft"
  gh api "repos/$REPO/git/ref/tags/$tag" >/dev/null || die "tag $tag does not exist"
  note "published release and tag: $tag"
}

do_publish() {
  local head phase id component publish_workflow
  need gh jq
  require_state
  head=$(require_head_unchanged)
  component=$(field component)
  require_clean
  phase=$(field phase)
  case "$phase" in
    clean-ready|publish-dispatched) ;;
    *) die 'run prepare and the build gate first' ;;
  esac
  case "$component" in
    php) publish_workflow=$PHP_PUBLISH_WORKFLOW ;;
    nginx) publish_workflow=$NGINX_PUBLISH_WORKFLOW ;;
    mysql) publish_workflow=$MYSQL_PUBLISH_WORKFLOW ;;
    *) die "unknown component: ${component:-none}" ;;
  esac

  if [[ -z $(field publish_run_id) ]]; then
    publish_preflight
    note "publishing clean run $(field clean_run_id) at $(field clean_commit)"
    note "candidate hashes:"
    note "$(field hashes)"
    id=$(dispatch "$publish_workflow" -f run_id="$(field clean_run_id)" -f commit="$head")
    set_field publish_run_id "$id"
    set_field phase 'publish-dispatched'
    note "publish run $id dispatched (D27: no UI approval)"
  fi

  # D27: the release environment no longer pauses for approval, so the
  # same command waits for the publish and verifies what it published.
  wait_run "$(field publish_run_id)" "$component publish" "$head"
  verify_published
  set_field published 'true'
  set_field phase 'published'
}

print_sign_block() {
  cat <<'EOF'
SIGN GATE: catalog payload is ready. No key was touched.
Sign, verify and upload in another terminal; this command is waiting and continues on its own.

  openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem | \
    ./target/debug/ck-release sign --payload catalog/payload-v1.json --key - \
      --previous catalog/catalog-v1.json --out catalog/catalog-v1.json && \
  ./target/debug/ck-release verify catalog/catalog-v1.json --payload catalog/payload-v1.json && \
  gh release upload catalog-v1 catalog/catalog-v1.json -R ckm-php/ckm-dev --clobber
EOF
}

require_clean_checkout() {
  local expected=$1 status local_head
  need git
  status=$(git status --porcelain)
  [[ -z $status ]] || die 'checkout is dirty; commit or stash changes before preparing the catalog'
  local_head=$(git rev-parse HEAD)
  [[ $local_head == "$expected" ]] || die "checkout is at $local_head, not $expected"
}

# The published catalog is a signed envelope. The local committed
# catalog/catalog-v1.json is the signing baseline: it must equal the
# published bytes, and its embedded payload names the runtimes the new
# catalog must carry. The payload is always built over that whole set plus
# the newly published tag, at one sequence higher.
do_catalog_prepare() {
  local head component tag ck expiry base target t dir signer f n=0 total=0 expected counted
  local -a current=() tags=()
  need gh jq cargo cmp
  require_state
  head=$(require_head_unchanged)
  require_clean_checkout "$head"
  component=$(field component)
  case "$component" in
    php|nginx|mysql) [[ $(field published) == true ]] || die 'publish is not complete' ;;
    resign) ;;
    *) die "unknown component: ${component:-none}" ;;
  esac
  if [[ $(field catalog_prepared) == true ]]; then
    note 'catalog payload already prepared; catalog/release.sh auto prints the sign block and waits for it'
    return 0
  fi

  export PATH="$HOME/.cargo/bin:$PATH"
  cargo build -q --locked -p ck-release
  ck=target/debug/ck-release

  case "$RELEASES_DIR" in
    "$STATE_DIR"/*) ;;
    *) die "unsafe releases directory: $RELEASES_DIR" ;;
  esac

  if ! gh release download "$CATALOG_TAG" -R "$REPO" -p catalog-v1.json -O - \
    | cmp -s - catalog/catalog-v1.json; then
    die 'the published catalog differs from the local catalog/catalog-v1.json;
  fetch main and re-check: the conductor signs on top of that baseline'
  fi
  local payload_json
  payload_json=$(mktemp "$STATE_DIR/.payload.XXXXXX")
  if ! jq -j '.payload | @base64d' catalog/catalog-v1.json >"$payload_json"; then
    rm -f "$payload_json"
    die 'cannot read the payload inside catalog/catalog-v1.json'
  fi
  base=$(jq -r '.sequence // 0' "$payload_json")
  [[ $base =~ ^[1-9][0-9]*$ ]] || die 'the published catalog has no sequence'
  target=$((base + 1))
  while IFS= read -r tag; do
    [[ -n $tag ]] && current+=("$tag")
  done < <(jq -r '.runtimes[] | "\(.name)-\(.version)"' "$payload_json")
  rm -f "$payload_json"
  [[ ${#current[@]} -gt 0 ]] || die 'the published catalog lists no runtimes'

  tags=("${current[@]}")
  if [[ $component != resign ]]; then
    tag=$(field tag)
    [[ -n $tag ]] || die 'no release tag recorded'
    for t in "${current[@]}"; do
      [[ $t != "$tag" ]] || die "$tag is already in the published catalog"
    done
    tags+=("$tag")
  fi

  rm -rf -- "$RELEASES_DIR"
  mkdir -p "$RELEASES_DIR"
  for t in "${tags[@]}"; do
    gh release download "$t" -R "$REPO" -D "$RELEASES_DIR/$t"
  done
  for dir in "$RELEASES_DIR"/*/; do
    [[ -d $dir ]] || die "not a folder in the releases set: $dir"
    t=$(basename "$dir")
    # Each release attests against the workflow that published it, and
    # carries the archive count of its platform set: two for PHP and Nginx
    # (D26 keeps them on Linux and macOS), one for MySQL (Linux only).
    case "$t" in
      php-*) signer="$PHP_PUBLISH_WORKFLOW"; expected=2 ;;
      nginx-*) signer="$NGINX_PUBLISH_WORKFLOW"; expected=2 ;;
      mysql-*) signer="$MYSQL_PUBLISH_WORKFLOW"; expected=1 ;;
      *) die "unknown runtime in the releases set: $t" ;;
    esac
    counted=0
    for f in "$dir"/*.tar.gz; do
      [[ -e $f ]] || continue
      gh attestation verify "$f" --repo "$REPO" \
        --signer-workflow "$REPO/.github/workflows/$signer"
      counted=$((counted + 1))
    done
    [[ $counted -eq $expected ]] ||
      die "expected $expected verified archives for $t, got $counted"
    n=$((n + counted))
    total=$((total + expected))
  done
  local expected_count
  expected_count=$total
  [[ $n -eq $expected_count ]] || die "expected $expected_count verified archives, got $n"

  expiry=$(expiry_90_days)
  "$ck" payload build --releases "$RELEASES_DIR" \
    --sequence "$target" --expires "$expiry" \
    --out catalog/payload-v1.json
  local expected_set sorted
  sorted=$(printf '%s\n' "${tags[@]}" | LC_ALL=C sort)
  expected_set=${sorted//$'\n'/,}
  jq -e --argjson target "$target" --arg expected "$expected_set" '
    .sequence == $target and
    (([.runtimes[] | "\(.name)-\(.version)"] | sort | join(",")) == $expected) and
    all(.runtimes[];
      (if .name == "mysql"
       then ([.artifacts[] | "\(.os)/\(.arch)"] | sort) == ["linux/x86_64"]
       else ([.artifacts[] | "\(.os)/\(.arch)"] | sort) == ["linux/x86_64", "macos/aarch64"]
       end)) and
    all(.runtimes[].artifacts[];
      (.url | startswith("https://github.com/ckm-php/ckm-dev/releases/download/")))
  ' catalog/payload-v1.json >/dev/null
  "$ck" assets verify --payload catalog/payload-v1.json --releases "$RELEASES_DIR"

  local summary
  if [[ $component == resign ]]; then
    summary='re-sign'
  else
    summary="$component ${tag#"$component"-}"
  fi
  set_field catalog_prepared 'true'
  set_field phase 'catalog-prepared'
  set_field base_sequence "$base"
  set_field target_sequence "$target"
  set_field expiry "$expiry"
  set_field summary "$summary"
  note "catalog payload ready: sequence $target, expires $expiry ($summary)"
}

# True when the local envelope carries exactly the prepared payload bytes:
# the one human step, the offline sign, is done.
catalog_signed_locally() {
  [[ -f catalog/catalog-v1.json ]] && jq -j '.payload | @base64d' catalog/catalog-v1.json 2>/dev/null \
    | cmp -s - catalog/payload-v1.json
}

# Signs, verifies and uploads with the owner's passphrase-free default key
# A (D28), so one command runs a release end to end. Nothing is prompted:
# a key that needs a passphrase, or no key at all, leaves the manual block
# in place. Fails without side effects on any step it cannot complete.
sign_with_default_key() {
  local key="$HOME/.ck-dev-keys/ck-catalog-key-a.pem"
  [[ -f $key ]] || return 1
  openssl pkey -in "$key" -noout -passin pass: >/dev/null 2>&1 || return 1
  export PATH="$HOME/.cargo/bin:$PATH"
  cargo build -q --locked -p ck-release || return 1
  local ck=target/debug/ck-release
  note "signing with the default key A (D28): $key"
  "$ck" sign --payload catalog/payload-v1.json \
    --previous catalog/catalog-v1.json --out catalog/catalog-v1.json || return 1
  "$ck" verify catalog/catalog-v1.json --payload catalog/payload-v1.json || return 1
  gh release upload catalog-v1 catalog/catalog-v1.json -R "$REPO" --clobber || return 1
}

# The sign gate is the one human step left, so this command waits through
# it: the printed block goes to another terminal, and the moment the signed
# envelope lands, the run continues on its own. Ctrl+C pauses the wait —
# nothing is lost; `auto` resumes it. `CK_RELEASE_SIGN_WAIT` bounds the
# wait in seconds, for tests only; unset, it waits as long as the owner
# takes.
wait_for_sign() {
  if catalog_signed_locally; then
    return 0
  fi
  print_sign_block
  note 'waiting for the offline sign... (Ctrl+C pauses; catalog/release.sh auto resumes)'
  local deadline=''
  if [[ -n ${CK_RELEASE_SIGN_WAIT:-} ]]; then
    deadline=$(( $(date +%s) + CK_RELEASE_SIGN_WAIT ))
  fi
  while ! catalog_signed_locally; do
    sleep "$POLL_SECONDS"
    if [[ -n $deadline ]]; then
      (( $(date +%s) < deadline )) || die 'the offline sign was not completed; paste the printed block in another terminal, then run: catalog/release.sh auto'
    fi
  done
}

# After the sign: the envelope must be the one GitHub serves. The sign
# block chains sign, verify and upload, so the upload lands seconds after
# the local file — a few polls cover it.
uploaded_catalog_matches() {
  gh release download catalog-v1 -R "$REPO" -p catalog-v1.json -O - 2>/dev/null \
    | cmp -s - catalog/catalog-v1.json
}

# The sign gate waited through, the catalog check dispatched and green:
# the phase completes only after that run succeeds.
do_catalog_run() {
  local prev id head target summary tries=0
  need gh jq cmp openssl cargo
  require_state
  head=$(require_head_unchanged)
  [[ $(field catalog_prepared) == true ]] || die 'run catalog-prepare first'
  # D28: a passphrase-free default key signs, verifies and uploads by
  # itself; without one, the manual block is printed and waited for.
  if ! catalog_signed_locally; then
    sign_with_default_key || true
  fi
  wait_for_sign
  until uploaded_catalog_matches; do
    sleep "$POLL_SECONDS"
    tries=$((tries + 1))
    (( tries < 10 )) || die 'uploaded catalog differs from the local signed file; run the printed upload step, then: catalog/release.sh auto'
  done

  prev=$(field catalog_run_id)
  if [[ -z $prev ]]; then
    id=$(dispatch "$CATALOG_WORKFLOW" -f mode=run)
    set_field catalog_run_id "$id"
  else
    id=$prev
  fi
  wait_run "$id" 'Catalog check run' "$head"
  set_field phase 'catalog-checked'
  target=$(field target_sequence)
  summary=$(field summary)
  cat <<EOF
CATALOG CHECK GREEN.
Commit and push only these two files yourself:

  git add catalog/payload-v1.json catalog/catalog-v1.json && \\
  git commit -m "chore(catalog): catalog sequence $target ($summary)" -- catalog/payload-v1.json catalog/catalog-v1.json && \\
  git push
EOF
}

cmd_auto() {
  local head phase component=${1:-} lines=${2:-} recorded
  require_state
  head=$(current_head)
  phase=$(field phase)
  if [[ $phase == catalog-checked && $head != $(field head) ]]; then
    # D27: a completed release's record archives itself; this command then
    # starts the requested release from a fresh state.
    archive_state 'the previous release is complete and its commit is pushed'
    state_init
    phase='new'
  fi
  if [[ -n $component ]]; then
    case "$component" in
      php|nginx|mysql) ;;
      *) die "unknown component: $component (php, nginx or mysql)" ;;
    esac
    recorded=$(field component)
    if [[ -z $recorded ]]; then
      [[ $phase == new ]] || die 'an in-flight release is recorded; finish it first'
      set_field component "$component"
    elif [[ $recorded != "$component" ]]; then
      die "an in-flight $recorded release is recorded; finish it first"
    fi
  fi
  component=$(field component)
  if [[ $component == php && $phase == new && -z $(field scope_lines) ]]; then
    [[ -n $lines ]] || lines=$PHP_LINES_DEFAULT
    set_field scope_lines "$lines"
    set_field scope_oses "$PHP_OSES"
  fi

  # D27: with no UI approval, one command drives every safe phase in one
  # invocation — CI check, build dispatch and wait, candidate verification,
  # publish dispatch and wait, catalog payload — and, with the sign, all
  # the way to the green catalog check (D28). Each step still records its
  # phase before the next begins, so an interrupted command resumes where
  # it stopped.
  case "$phase" in
    new)
      case "$component" in
        php|nginx|mysql)
          do_prepare
          do_verify_candidate
          do_publish
          [[ $(field phase) == published ]] && do_catalog_prepare && do_catalog_run
          ;;
        resign) do_catalog_prepare && do_catalog_run ;;
        '')
          die 'start with: catalog/release.sh auto php|nginx|mysql, or catalog/release.sh re-sign'
          ;;
        *) die "unknown component: $component" ;;
      esac
      ;;
    build-dispatched)
      do_verify_candidate
      do_publish
      [[ $(field phase) == published ]] && do_catalog_prepare && do_catalog_run
      ;;
    clean-ready)
      do_publish
      [[ $(field phase) == published ]] && do_catalog_prepare && do_catalog_run
      ;;
    publish-dispatched)
      do_publish
      [[ $(field phase) == published ]] && do_catalog_prepare && do_catalog_run
      ;;
    published)
      do_catalog_prepare && do_catalog_run
      ;;
    catalog-prepared)
      do_catalog_run
      ;;
    catalog-checked)
      do_catalog_run
      ;;
    *)
      die "unknown phase: $phase"
      ;;
  esac
}

cmd_resign() {
  local phase head
  require_state
  head=$(current_head)
  phase=$(field phase)
  if [[ $phase == catalog-checked && $head != $(field head) ]]; then
    archive_state 'the previous release is complete and its commit is pushed'
    state_init
    phase='new'
  fi
  if [[ -z $(field component) ]]; then
    [[ $phase == new ]] || die 'an in-flight release is recorded; finish it first'
    set_field component 'resign'
  fi
  [[ $(field component) == resign ]] || die "an in-flight $(field component) release is recorded; finish it first"
  phase=$(field phase)
  case "$phase" in
    new) do_catalog_prepare ;;
    catalog-prepared|catalog-checked) do_catalog_run ;;
    *) die "unexpected phase for a re-sign: $phase" ;;
  esac
}

cmd_next() {
  local phase component head
  if [[ ! -f $STATE_FILE ]]; then
    note 'No state yet. Run: catalog/release.sh auto php|nginx|mysql (or re-sign)'
    return 0
  fi
  require_state
  phase=$(field phase)
  component=$(field component)
  head=$(current_head)
  if [[ $phase == catalog-checked && $head != $(field head) ]]; then
    note 'The previous release is complete and pushed. The next one archives its state automatically:'
    note '  catalog/release.sh auto php|nginx|mysql'
    return 0
  fi
  case "$phase" in
    new)
      if [[ -z $component ]]; then
        note 'Next: catalog/release.sh auto php|nginx|mysql (or catalog/release.sh re-sign)'
      else
        note "Next: catalog/release.sh auto (starts the $component release)"
      fi
      ;;
    build-dispatched)
      note "Wait for $(field component) build run $(field clean_run_id) to finish green, then run: catalog/release.sh auto"
      ;;
    clean-ready) note 'Next: catalog/release.sh auto (dispatches the publish and waits for it)' ;;
    publish-dispatched) note 'The publish run is in flight; run: catalog/release.sh auto to wait for it' ;;
    published) note 'Next: catalog/release.sh auto (prepares the catalog payload)' ;;
    catalog-prepared) note 'The sign block is with you: sign and upload in another terminal, then let auto finish (or run catalog/release.sh auto to wait for it)' ;;
    catalog-checked) note 'Commit/push the two catalog JSON files; the release is done' ;;
    *) die "unknown phase: $phase" ;;
  esac
}

cmd_prepare() {
  local component=${1:-}
  case "$component" in
    php|nginx|mysql) ;;
    *) die 'usage: catalog/release.sh prepare <php|nginx|mysql> [lines] [commit]' ;;
  esac
  shift
  local lines=${1:-} commit='' recorded
  if [[ $lines =~ ^[0-9a-f]{40}$ ]]; then
    commit=$lines
    lines=''
  elif [[ -n ${2:-} ]]; then
    commit=$2
  fi
  require_state
  recorded=$(field component)
  if [[ -z $recorded ]]; then
    set_field component "$component"
    if [[ $component == php ]]; then
      [[ -n $lines ]] || lines=$PHP_LINES_DEFAULT
      set_field scope_lines "$lines"
      set_field scope_oses "$PHP_OSES"
    fi
  elif [[ $recorded != "$component" ]]; then
    die "an in-flight $recorded release is recorded; finish it first"
  fi
  do_prepare "$commit"
  note 'Next: catalog/release.sh auto (after the build finishes)'
}

cmd_publish() {
  do_publish
  if [[ $(field phase) == published ]]; then
    note 'Next: catalog/release.sh catalog-prepare'
  fi
}

usage() {
  cat <<'EOF'
usage: catalog/release.sh <auto|re-sign|next|prepare|publish|catalog-prepare|catalog-run> [component] [lines|commit]

  auto [php|nginx|mysql] [lines]  run every safe phase, wait at the offline sign,
                                   and continue by itself to the green catalog check
  re-sign                   refresh the catalog expiry at the next sequence
  next                      show the current phase and exact next action
  prepare <php|nginx|mysql> [lines] [commit]  CI check and clean build dispatch
  publish                   dispatch or resume the protected publish
  catalog-prepare           download, attest, build and verify the catalog payload
  catalog-run               check the uploaded catalog and print the commit hint
EOF
}

main() {
  local command=${1:-next}
  shift || true
  case "$command" in
    auto) cmd_auto "$@" ;;
    re-sign) cmd_resign ;;
    next) cmd_next ;;
    prepare) cmd_prepare "$@" ;;
    publish) cmd_publish ;;
    catalog-prepare) do_catalog_prepare ;;
    catalog-run) do_catalog_run ;;
    -h|--help|help) usage ;;
    *) usage >&2
      die "unknown command: $command"
      ;;
  esac
}

main "$@"
