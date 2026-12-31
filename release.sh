#!/usr/bin/env bash
# The release command: one job per runtime build, one catalog operation, or
# the app's own build, each from the up-front checks to its checked end.
#
#   ./release.sh desktop                     build and install-test the deb
#   ./release.sh desktop --release <x.y.z>   the app release: version commit,
#                                            build, draft, your Publish click,
#                                            then its signed catalog entry
#   ./release.sh php <line> [--build-only]   one PHP line (such as 8.5)
#   ./release.sh php <line> --allow-stale-backports "<reason>"
#                                            release an end-of-life line whose
#                                            pin no longer matches Remi's branch
#   ./release.sh nginx | mysql | valkey | mailpit | composer | phpmyadmin
#                | adminer | postgresql [--build-only]
#   ./release.sh node <major> [--build-only] one Node major (such as 22)
#   ./release.sh <runtime job> <runtime job>...   several at once, such as
#                                            valkey mailpit, php 8.5 nginx or
#                                            node 16 node 18
#   ./release.sh re-sign                     the same runtime set, next sequence
#   ./release.sh withdraw <name> <version> [--last]   the set without it
#   ./release.sh withdraw app <x.y.z>        the catalog without the app entry
#   ./release.sh restore <name> <version>    a withdrawn version back
#   ./release.sh status                      every job's phase (read-only)
#   ./release.sh <job> --retry               dispatch again after a failed run
#   ./release.sh <job> --restart             archive the job's state, start over
#   ./release.sh <job> --full                build the catalog from every release
#                                            again, not on the served one
#
# Each job keeps its own state in ~/ck-release-work/jobs/<job>.json, and the
# same command resumes it at any phase. One driver loop runs exactly one step
# per phase as a plain statement, and every external check inside a step ends
# in `|| die`. Bash ignores errexit inside anything called from a condition,
# so no step is ever called from one: a failed check cannot reach a later
# phase.
#
# It signs only with the owner's passphrase-free default key (D28), and
# otherwise waits for the owner's offline sign. Its writes to GitHub are
# workflow dispatches, one asset (it replaces catalog-v1.json on the fixed
# release catalog-v1) and two kinds of commit, each pushed to main as a
# fast-forward, never forced: after a green catalog check, one commit of
# exactly the two catalog files and RELEASES.md; for an app release, one
# version commit of Cargo.toml, Cargo.lock and MIN_SEQUENCE. A checkout that
# is not exactly that stops before committing. It never creates, publishes,
# edits or deletes a release (an app draft is the owner's to publish) and
# never runs the app.
set -euo pipefail
shopt -s inherit_errexit
IFS=$'\n\t'

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
# The release version patterns (D43), shared with the build scripts.
# shellcheck source=build/php/lib/version.sh
. "$ROOT/build/php/lib/version.sh"

REPO='ckm-php/ckm-dev'
# The checkout's origin must be this repository on GitHub before a push.
ORIGIN_RE='^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)'"$REPO"'(\.git)?$'
CI_WORKFLOW='ci.yml'
# The paths ci.yml's push trigger ignores (`paths-ignore`): a push that
# changes only these runs no CI, so the run of an earlier commit speaks for
# it. Kept equal to ci.yml's list (the self-test compares them).
CI_IGNORED='catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md'
# How far below main's head a CI run is looked for.
CI_CHAIN_MAX=50
CHECK_WORKFLOW='catalog-check.yml'
CATALOG_TAG='catalog-v1'
MAX_CANDIDATE_AGE_DAYS=7
STATE_VERSION=3
CK="$ROOT/target/debug/ck-release"
NOTES_DIR='catalog/notes'
DEFAULT_KEY="$HOME/.ck-dev-keys/ck-catalog-key-a.pem"
TRUST_RS='crates/ck-core/src/catalog/trust.rs'
# The app's version and its catalog entry: three plain numbers.
APP_VERSION_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

# The app build (desktop-build.yml): its artifact and its jobs, by the exact
# names the workflow gives them.
DESKTOP_WORKFLOW='desktop-build.yml'
DESKTOP_ARTIFACT='ck-dev-linux-deb'
JOB_DEB='Linux deb (ubuntu-24.04)'
JOB_INSTALL='Install test (ubuntu:24.04 container and runner)'
JOB_DRAFT='Draft release'

# Wait budgets in minutes. When one runs out the run is still going, and the
# same command picks it up again.
WAIT_CI=45
# How long a push's CI run may take to appear on GitHub.
WAIT_CI_START=10
WAIT_PHP_BUILD=300
WAIT_RUNTIME_BUILD=90
WAIT_PUBLISH=90
WAIT_DESKTOP=120
WAIT_CHECK=60

# How long after a publish dispatch --restart waits for its run to appear
# before it believes none was made, in seconds. GitHub can take minutes to
# list a dispatched run.
PUBLISH_RESTART_WINDOW=600

# The runtime jobs: each builds, publishes and catalogs one runtime release.
RUNTIME_KIND_RE='^(php|nginx|mysql|valkey|mailpit|composer|phpmyadmin|adminer|node|postgresql)$'

RUNTIME_PHASES='new ready build-dispatched build-failed candidate-ready publish-dispatched publish-failed published catalog-pinned catalog-prepared catalog-signed catalog-uploaded check-dispatched check-failed checked committed done'
CATALOG_PHASES='new catalog-pinned catalog-prepared catalog-signed catalog-uploaded check-dispatched check-failed checked committed done'
DESKTOP_PHASES='new bumping bump-committed bumped ready build-dispatched build-failed built drafted published catalog-pinned catalog-prepared catalog-signed catalog-uploaded check-dispatched check-failed checked committed done'

# The command that resumes a job, from its state file.
JQ_COMMAND='def command:
  if .kind == "php" or .kind == "node" then "./release.sh \(.kind) \(.line)"
  elif .kind == "desktop" then "./release.sh desktop" + (if .release == "true" then " --release \(.target_version)" else "" end)
  elif .kind == "withdraw" or .kind == "restore" then
    "./release.sh \(.kind) \(.target_name) \(.target_version)" + (if .last == "true" then " --last" else "" end)
  else "./release.sh \(.kind)" end;'

STATE_DIR="${CK_RELEASE_STATE_DIR:-$HOME/ck-release-work}"
JOBS_DIR="$STATE_DIR/jobs"
ARCHIVE_DIR="$JOBS_DIR/archive"
MARKER="$STATE_DIR/catalog.owner"
LEGACY_STATE="$STATE_DIR/release-state.json"
POLL_SECONDS="${CK_RELEASE_POLL_SECONDS:-15}"
FIND_TRIES="${CK_RELEASE_FIND_TRIES:-12}"
# Tests only: cap every run wait at this many polls, and bound the sign wait
# and the wait for the owner's Publish click in seconds. Unset, the budgets
# above apply and the two waits for the owner are unbounded.
MAX_POLLS="${CK_RELEASE_MAX_POLLS:-}"
SIGN_WAIT="${CK_RELEASE_SIGN_WAIT:-}"
PUBLISH_WAIT="${CK_RELEASE_PUBLISH_WAIT:-}"

# The job at hand, set by main and configure_job.
JOB='' KIND='' LINE='' MODE='' BUILD_ONLY=false
RELEASE=false LAST=false FULL=false CATALOG_ONLY=false TARGET_NAME='' TARGET_VERSION=''
# The owner's reason to release a PHP line whose backports pin no longer
# matches Remi's branch; empty refuses such a release.
STALE_BACKPORTS_REASON=''
STATE_FILE='' WORK='' LOCK_FILE=''
TITLE='' BUILD_WORKFLOW='' PUBLISH_WORKFLOW='' BUILD_BUDGET=0 VERSION_RE=''
# The `name` input of the shared repack workflows; empty for a runtime with
# its own build and publish pair.
REPACK_NAME=''
# A runtime job's active platforms (<os>-<cpu>, one per line), read in main.
PLATFORMS=''
# Set only when a several-job command runs this job for one pass: the pass,
# and the phase at which the job hands back to the next one.
BATCH_STEP='' STOP_AT=''

die() {
  printf 'release: error: %s\n' "$1" >&2
  exit 1
}

note() {
  printf 'release: %s\n' "$1" >&2
}

need() {
  local tool
  for tool in "$@"; do
    command -v "$tool" >/dev/null 2>&1 || die "missing command: $tool"
  done
}

now() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

parse_date() { # <RFC 3339 UTC time> -> epoch seconds
  local out
  if out=$(date -u -d "$1" +%s 2>/dev/null); then
    printf '%s\n' "$out"
    return 0
  fi
  out=$(date -u -j -f '%Y-%m-%dT%H:%M:%SZ' "$1" +%s) || die "cannot read the time: ${1:-none}"
  printf '%s\n' "$out"
}

expiry_90_days() {
  local out
  if out=$(date -u -d '+90 days' +%Y-%m-%dT00:00:00Z 2>/dev/null); then
    printf '%s\n' "$out"
    return 0
  fi
  out=$(date -u -v+90d +%Y-%m-%dT00:00:00Z) || die 'cannot compute the catalog expiry'
  printf '%s\n' "$out"
}

new_nonce() {
  local hex
  hex=$(od -An -N8 -tx1 /dev/urandom) || die 'cannot read /dev/urandom'
  hex=${hex//[[:space:]]/}
  [[ $hex =~ ^[0-9a-f]{16}$ ]] || die 'cannot make a request id'
  printf 'req-%s\n' "$hex"
}

sha256_of() {
  local out
  out=$(sha256sum -- "$1") || die "cannot hash $1"
  printf '%s\n' "${out%% *}"
}

same_bytes() { # <a> <b> -> yes or no
  local status=0
  cmp -s -- "$1" "$2" || status=$?
  case $status in
    0) printf 'yes\n' ;;
    1) printf 'no\n' ;;
    *) die "cannot compare $1 with $2" ;;
  esac
}

job_command() {
  local last=''
  case $KIND in
    php | node) printf './release.sh %s %s\n' "$KIND" "$LINE" ;;
    desktop)
      if [[ $RELEASE == true ]]; then
        printf './release.sh desktop --release %s\n' "$TARGET_VERSION"
      else
        printf './release.sh desktop\n'
      fi
      ;;
    withdraw | restore)
      if [[ $LAST == true ]]; then
        last=' --last'
      fi
      printf './release.sh %s %s %s%s\n' "$KIND" "$TARGET_NAME" "$TARGET_VERSION" "$last"
      ;;
    *) printf './release.sh %s\n' "$KIND" ;;
  esac
}

runtime_version_re() { # <name>
  local re
  case $1 in
    php | nginx | valkey | mailpit | composer | phpmyadmin | adminer | node) re=$(ck_release_version_re 3) ;;
    # MySQL's versions have four numbers, PostgreSQL's two.
    mysql) re=$(ck_release_version_re 4) ;;
    postgresql) re=$(ck_release_version_re 2) ;;
    *) die "not a runtime name: ${1:-none} (php, nginx, mysql, valkey, mailpit, composer, phpmyadmin, adminer, node or postgresql)" ;;
  esac
  printf '^%s$\n' "$re"
}

# ------------------------------------------------------------------ state

configure_job() {
  local re
  case $KIND in
    withdraw | restore)
      if [[ $TARGET_NAME == app ]]; then
        [[ $KIND == withdraw ]] || die 'restore takes a runtime; a withdrawn app comes back with a new app release (./release.sh desktop --release <x.y.z>)'
        [[ $LAST != true ]] || die '--last is for runtimes; withdraw app needs none'
        [[ $TARGET_VERSION =~ $APP_VERSION_RE ]] || die "not an app version: $TARGET_VERSION (such as 0.3.0)"
      else
        re=$(runtime_version_re "$TARGET_NAME")
        [[ $TARGET_VERSION =~ $re ]] || die "not a $TARGET_NAME release version: $TARGET_VERSION"
      fi
      CATALOG_ONLY=true
      ;;
    re-sign) CATALOG_ONLY=true ;;
    desktop)
      if [[ $RELEASE == true ]]; then
        [[ $TARGET_VERSION =~ $APP_VERSION_RE ]] || die "not an app version: $TARGET_VERSION (three plain numbers, such as 0.3.0)"
      fi
      ;;
  esac
  case $KIND in
    php)
      TITLE=PHP BUILD_WORKFLOW=php-build.yml PUBLISH_WORKFLOW=php-publish.yml
      BUILD_BUDGET=$WAIT_PHP_BUILD
      VERSION_RE=$(runtime_version_re php)
      ;;
    nginx)
      TITLE=Nginx BUILD_WORKFLOW=nginx-build.yml PUBLISH_WORKFLOW=nginx-publish.yml
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re nginx)
      ;;
    mysql)
      TITLE=MySQL BUILD_WORKFLOW=mysql-build.yml PUBLISH_WORKFLOW=mysql-publish.yml
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re mysql)
      ;;
    valkey)
      TITLE=Valkey BUILD_WORKFLOW=valkey-build.yml PUBLISH_WORKFLOW=valkey-publish.yml
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re valkey)
      ;;
    mailpit)
      TITLE=Mailpit BUILD_WORKFLOW=repack-build.yml PUBLISH_WORKFLOW=repack-publish.yml
      REPACK_NAME=mailpit
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re mailpit)
      ;;
    composer)
      TITLE=Composer BUILD_WORKFLOW=repack-build.yml PUBLISH_WORKFLOW=repack-publish.yml
      REPACK_NAME=composer
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re composer)
      ;;
    phpmyadmin)
      TITLE=phpMyAdmin BUILD_WORKFLOW=repack-build.yml PUBLISH_WORKFLOW=repack-publish.yml
      REPACK_NAME=phpmyadmin
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re phpmyadmin)
      ;;
    adminer)
      TITLE=Adminer BUILD_WORKFLOW=repack-build.yml PUBLISH_WORKFLOW=repack-publish.yml
      REPACK_NAME=adminer
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re adminer)
      ;;
    # Each Node major is its own job and release, through the repack pair's
    # `line` input. TITLE is the release title release-drafts.sh gives it.
    node)
      TITLE=Node.js BUILD_WORKFLOW=repack-build.yml PUBLISH_WORKFLOW=repack-publish.yml
      REPACK_NAME=node
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re node)
      ;;
    postgresql)
      TITLE=PostgreSQL BUILD_WORKFLOW=postgresql-build.yml PUBLISH_WORKFLOW=postgresql-publish.yml
      BUILD_BUDGET=$WAIT_RUNTIME_BUILD
      VERSION_RE=$(runtime_version_re postgresql)
      ;;
    re-sign | withdraw | restore | desktop) ;;
    *) die "unknown job kind: $KIND" ;;
  esac
  STATE_FILE="$JOBS_DIR/$JOB.json"
  LOCK_FILE="$JOBS_DIR/$JOB.lock"
  WORK="$STATE_DIR/work/$JOB"
  mkdir -p -- "$JOBS_DIR" "$WORK" || die "cannot create $STATE_DIR"
  chmod 700 -- "$STATE_DIR" "$JOBS_DIR" "$STATE_DIR/work" "$WORK" || die "cannot protect $STATE_DIR"
}

# One command per job at a time: a second one would dispatch, sign or upload
# from the same state. The lock is per job, so a runtime job waiting for its
# build or sign never blocks the app's build or another line. The kernel
# drops it when the command exits, however it exits.
lock_job() {
  exec 9>"$LOCK_FILE" || die "cannot open $LOCK_FILE"
  flock -n 9 || die "another ./release.sh is working on job $JOB; let it finish (or stop it), then run: $(job_command)"
}

# What a job is: the same command resumes only the same operation.
current_identity() {
  local release=''
  if [[ $KIND == desktop ]]; then
    release=$RELEASE
  fi
  printf '%s|%s|%s|%s|%s\n' "$KIND" "$LINE" "$TARGET_NAME" "$TARGET_VERSION" "$release"
}

init_state() {
  local tmp at release=''
  at=$(now)
  if [[ $KIND == desktop ]]; then
    release=$RELEASE
  fi
  tmp=$(mktemp "$JOBS_DIR/.state.XXXXXX") || die 'cannot create the state file'
  jq -n --argjson version "$STATE_VERSION" --arg job "$JOB" --arg kind "$KIND" \
    --arg line "$LINE" --arg target_name "$TARGET_NAME" --arg target_version "$TARGET_VERSION" \
    --arg release "$release" --arg at "$at" \
    '{version: $version, job: $job, kind: $kind, line: $line, target_name: $target_name,
      target_version: $target_version, release: $release, phase: "new",
      created_at: $at, updated_at: $at}' >"$tmp" || die 'cannot write the state file'
  chmod 600 -- "$tmp" || die 'cannot protect the state file'
  mv -- "$tmp" "$STATE_FILE" || die 'cannot write the state file'
}

field() {
  jq -r --arg key "$1" '.[$key] // "" | tostring' "$STATE_FILE" || die "cannot read $STATE_FILE"
}

set_fields() { # <key> <value> [<key> <value>...]
  local tmp at
  local -a args=()
  while (($# >= 2)); do
    args+=(--arg "$1" "$2")
    shift 2
  done
  (($# == 0)) || die 'internal: set_fields takes key and value pairs'
  at=$(now)
  tmp=$(mktemp "$JOBS_DIR/.state.XXXXXX") || die 'cannot write the state file'
  jq "${args[@]}" --arg __at "$at" \
    '. + ($ARGS.named | del(.__at)) | .updated_at = $ARGS.named.__at' \
    "$STATE_FILE" >"$tmp" || die 'cannot write the state file'
  chmod 600 -- "$tmp" || die 'cannot protect the state file'
  mv -- "$tmp" "$STATE_FILE" || die 'cannot write the state file'
}

phase_of() { # <job> -> its phase, or nothing when it has no state
  local file="$JOBS_DIR/$1.json"
  [[ -f $file ]] || return 0
  jq -r '.phase // ""' "$file" || die "cannot read $file"
}

state_command() { # <state file> -> the command that resumes it
  jq -r "$JQ_COMMAND command" "$1" || die "cannot read $1"
}

known_phase() {
  local phases=$RUNTIME_PHASES
  if [[ $CATALOG_ONLY == true ]]; then
    phases=$CATALOG_PHASES
  elif [[ $KIND == desktop ]]; then
    # A test-mode build uses the first phases only (new to build-failed,
    # then done); either kind of state is read, so --restart can archive it.
    phases=$DESKTOP_PHASES
  fi
  case " $phases " in
    *" $1 "*) ;;
    *) die "the $JOB state holds an unknown phase: ${1:-none}" ;;
  esac
}

archive_job() { # <reason>
  local dest
  mkdir -p -- "$ARCHIVE_DIR" || die "cannot create $ARCHIVE_DIR"
  dest="$ARCHIVE_DIR/$JOB-$(date -u +%Y%m%dT%H%M%SZ)-$RANDOM.json"
  mv -- "$STATE_FILE" "$dest" || die "cannot archive $STATE_FILE"
  release_marker
  rm -rf -- "$WORK" || die "cannot clear $WORK"
  mkdir -p -- "$WORK" || die "cannot create $WORK"
  chmod 700 -- "$WORK" || die "cannot protect $WORK"
  note "$1; archived the $JOB state to $dest"
}

# The old conductor's single state file cannot be read by this one: it
# archives itself (D27: no manual removal), naming what it held.
archive_legacy_state() {
  local held dest
  [[ -f $LEGACY_STATE ]] || return 0
  held=$(jq -r '"version \(.version // "?"), \(.component // "no") release at phase \(.phase // "?")"' \
    "$LEGACY_STATE" 2>/dev/null) || held='unreadable'
  dest="$LEGACY_STATE.bak-$(date -u +%Y%m%dT%H%M%SZ)"
  mv -- "$LEGACY_STATE" "$dest" || die "cannot archive $LEGACY_STATE"
  note "the old conductor's state ($held) was archived to $dest; if that release was in flight, check GitHub before going on"
}

load_state() {
  local version phase head commit identity wanted stored pushed released
  archive_legacy_state
  if [[ ! -f $STATE_FILE ]]; then
    init_state
    return 0
  fi
  version=$(jq -r '.version // "" | tostring' "$STATE_FILE") || die "cannot read $STATE_FILE"
  if [[ $version != "$STATE_VERSION" ]]; then
    archive_job "the $JOB state is version ${version:-unknown}, not $STATE_VERSION"
    init_state
    return 0
  fi
  phase=$(field phase)
  identity=$(jq -r '"\(.kind // "")|\(.line // "")|\(.target_name // "")|\(.target_version // "")|\(.release // "")"' \
    "$STATE_FILE") || die "cannot read $STATE_FILE"
  wanted=$(current_identity)
  stored=$(state_command "$STATE_FILE")
  if [[ $phase == 'done' ]]; then
    head=$(main_head)
    # A catalog job, and an app release, ends at its own push of the two
    # catalog files; a state from before the command pushed holds none, and
    # its catalog is on main once main moves. A test-mode build of the app
    # ends at its build commit.
    pushed=''
    released=$(field release)
    if [[ $KIND == desktop && $released != true ]]; then
      commit=$(field build_commit)
    else
      pushed=$(field catalog_push_commit)
      commit=$pushed
      if [[ -z $commit ]]; then
        commit=$(field catalog_commit)
      fi
    fi
    if [[ $head != "$commit" ]]; then
      archive_job "the last $JOB release is complete and main has moved on"
      init_state
      return 0
    fi
    if [[ $identity != "$wanted" && ($KIND == desktop || -n $pushed) ]]; then
      archive_job "the last $JOB job ($stored) is complete"
      init_state
      return 0
    fi
    [[ $identity == "$wanted" ]] ||
      die "job $JOB finished $stored at $commit, and its catalog commit is not on main yet; run $stored first: it commits and pushes it"
    if [[ $KIND != desktop && -z $pushed ]]; then
      note "job $JOB passed its catalog check before this command committed for you; it commits and pushes the two catalog files and RELEASES.md now"
      set_fields phase checked
      phase=checked
    fi
  fi
  if [[ $identity != "$wanted" ]]; then
    # Nothing was dispatched, signed or held before the up-front checks
    # passed, so another operation simply takes the job's place.
    if [[ $phase == new ]]; then
      archive_job "the last $JOB job ($stored) stopped at its up-front checks; starting $(job_command)"
      init_state
      return 0
    fi
    if [[ $KIND == desktop && $MODE == restart ]]; then
      note "the desktop job was started as $stored; --restart archives it"
    elif [[ $KIND == desktop ]]; then
      die "the desktop job was started as $stored; finish it with that command, or start over with: $(job_command) --restart"
    else
      die "job $JOB holds an unfinished $stored; finish it first, or start over with: $stored --restart"
    fi
  fi
  known_phase "$phase"
}

# Two jobs never prepare, sign or upload the catalog at once: both build on
# the published envelope and on the checkout's two catalog files.
acquire_marker() {
  local owner='' phase tmp
  if [[ -f $MARKER ]]; then
    owner=$(cat -- "$MARKER") || die "cannot read $MARKER"
  fi
  if [[ -n $owner && $owner != "$JOB" ]]; then
    [[ $owner =~ ^(php-[0-9]+\.[0-9]+|node-[0-9]+|nginx|mysql|valkey|mailpit|composer|phpmyadmin|adminer|postgresql|catalog-op|desktop)$ ]] || die "$MARKER names no known job: $owner"
    phase=$(phase_of "$owner")
    case $phase in
      catalog-pinned | catalog-prepared | catalog-signed)
        die "the catalog is busy: job $owner is at phase $phase. Finish it first; two jobs never prepare or sign the catalog at once"
        ;;
    esac
  fi
  tmp=$(mktemp "$STATE_DIR/.owner.XXXXXX") || die "cannot write $MARKER"
  printf '%s\n' "$JOB" >"$tmp" || die "cannot write $MARKER"
  mv -- "$tmp" "$MARKER" || die "cannot write $MARKER"
}

release_marker() {
  local owner
  [[ -f $MARKER ]] || return 0
  owner=$(cat -- "$MARKER") || die "cannot read $MARKER"
  if [[ $owner == "$JOB" ]]; then
    rm -f -- "$MARKER" || die "cannot remove $MARKER"
  fi
}

# ----------------------------------------------------------------- GitHub

main_head() {
  local json head
  json=$(gh api "repos/$REPO/commits/main") || die "cannot read main's head"
  head=$(jq -r '.sha // ""' <<<"$json") || die "cannot read main's head"
  [[ $head =~ ^[0-9a-f]{40}$ ]] || die "main's head is not a 40-hex commit: ${head:-none}"
  printf '%s\n' "$head"
}

require_clean_checkout() { # <commit>
  local status local_head
  status=$(git status --porcelain) || die 'cannot read the checkout status'
  [[ -z $status ]] || die "the checkout has local changes; commit or discard them first:
$status"
  local_head=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  [[ $local_head == "$1" ]] || die "the checkout is at $local_head, not main's head $1; update it first"
}

# One look at a run -> "<status>\t<conclusion>". An empty field becomes "-"
# inside jq, so the tab-separated read below never shifts a field. A run at
# another commit is refused whatever its status.
run_look() { # <run> <label> <commit>
  local json line status conclusion sha
  json=$(gh run view "$1" -R "$REPO" --json status,conclusion,headSha) || die "cannot read $2 run $1"
  line=$(jq -r '[(.status // ""), (.conclusion // ""), (.headSha // "")]
    | map(if . == "" then "-" else . end) | @tsv' <<<"$json") || die "cannot read $2 run $1"
  IFS=$'\t' read -r status conclusion sha <<<"$line"
  if [[ $sha != - && $sha != "$3" ]]; then
    die "$2 run $1 is at $sha, not $3"
  fi
  if [[ $status == completed && $sha != "$3" ]]; then
    die "$2 run $1 reports no commit; its result is not trusted"
  fi
  printf '%s\t%s\n' "$status" "$conclusion"
}

wait_run() { # <run> <label> <commit> <budget minutes> -> the conclusion
  local run=$1 label=$2 commit=$3 deadline polls=0 look status conclusion
  deadline=$(($(date +%s) + $4 * 60))
  while :; do
    look=$(run_look "$run" "$label" "$commit")
    IFS=$'\t' read -r status conclusion <<<"$look"
    note "$label run $run: $status $conclusion"
    if [[ $status == completed ]]; then
      printf '%s\n' "$conclusion"
      return 0
    fi
    polls=$((polls + 1))
    if [[ -n $MAX_POLLS ]] && ((polls >= MAX_POLLS)); then
      deadline=0
    fi
    if (($(date +%s) >= deadline)); then
      die "$label run $run is still running; run the same command again: $(job_command)"
    fi
    sleep "$POLL_SECONDS"
  done
}

# The runs of <workflow> whose title ends in this job's request id. It never
# takes "the newest run": a run without the id is someone else's. Of two
# runs with one id the oldest wins, and the other is reported. A run that
# reports no commit yet is not counted until it does.
find_run() { # <workflow> <nonce> <tries> -> "<id>\t<commit>", or nothing
  local workflow=$1 nonce=$2 tries=$3 n=0 json matches first id sha
  while :; do
    json=$(gh run list -R "$REPO" --workflow "$workflow" --event workflow_dispatch -L 100 \
      --json databaseId,displayTitle,headSha,createdAt) || die "cannot list the $workflow runs"
    matches=$(jq -r --arg nonce "$nonce" '
      [.[] | select(((.displayTitle // "") | split(" ") | last == $nonce) and ((.headSha // "") != ""))]
      | sort_by(.createdAt, .databaseId) | .[]
      | [(.databaseId | tostring), .headSha] | @tsv
    ' <<<"$json") || die "cannot read the $workflow runs"
    if [[ -n $matches ]]; then
      break
    fi
    n=$((n + 1))
    if ((n >= tries)); then
      return 0
    fi
    sleep "$POLL_SECONDS"
  done
  first=${matches%%$'\n'*}
  IFS=$'\t' read -r id sha <<<"$first"
  [[ $id =~ ^[1-9][0-9]*$ ]] || die "the $workflow run list holds a bad id: $id"
  [[ $sha =~ ^[0-9a-f]{40}$ ]] || die "$workflow run $id reports no commit"
  if [[ $matches == *$'\n'* ]]; then
    note "more than one $workflow run carries request $nonce; using the oldest, $id. The others: ${matches#*$'\n'}"
  fi
  printf '%s\t%s\n' "$id" "$sha"
}

# Records <prefix>_run_id from a run that carries <prefix>_nonce, when one
# was dispatched before this command stopped. <commit> is the commit the run
# must be at; empty records the run's own commit as <prefix>_commit.
record_run() { # <prefix> <commit> <id> <sha>
  local prefix=$1 commit=$2 id=$3 sha=$4
  if [[ -z $commit ]]; then
    set_fields "${prefix}_run_id" "$id" "${prefix}_commit" "$sha"
    return 0
  fi
  [[ $sha == "$commit" ]] || die "run $id carries this job's request but ran at $sha, not $commit: main moved during the dispatch. Run: $(job_command) --restart"
  set_fields "${prefix}_run_id" "$id"
}

# A publish dispatched twice can race its own release, so its run is
# polled for before the request is sent again.
adopt_run() { # <prefix> <workflow> <commit>
  local nonce run found id sha tries=1
  nonce=$(field "$1_nonce")
  run=$(field "$1_run_id")
  if [[ -z $nonce || -n $run ]]; then
    return 0
  fi
  if [[ $1 == publish ]]; then
    tries=$FIND_TRIES
  fi
  found=$(find_run "$2" "$nonce" "$tries")
  if [[ -z $found ]]; then
    note "no $2 run carries request $nonce; dispatching it again"
    return 0
  fi
  IFS=$'\t' read -r id sha <<<"$found"
  record_run "$1" "$3" "$id" "$sha"
  note "found $2 run $id for request $nonce, dispatched before the last command stopped"
}

# The request id is written to the state before the dispatch, so a command
# killed in between finds its run on the next start instead of dispatching
# twice. Each workflow puts the id in its run title (`run-name`). The
# dispatch time (epoch seconds) is written before the dispatch too.
dispatch_run() { # <prefix> <workflow> <commit> [-f key=value...]
  local prefix=$1 workflow=$2 commit=$3 nonce found id sha at
  shift 3
  nonce=$(field "${prefix}_nonce")
  if [[ -z $nonce ]]; then
    nonce=$(new_nonce)
    set_fields "${prefix}_nonce" "$nonce"
  fi
  at=$(date +%s) || die 'cannot read the clock'
  set_fields "${prefix}_dispatched_at" "$at"
  note "dispatching $workflow (request $nonce)"
  gh workflow run "$workflow" -R "$REPO" --ref main "$@" -f request="$nonce" >&2 || die "cannot dispatch $workflow"
  found=$(find_run "$workflow" "$nonce" "$FIND_TRIES")
  [[ -n $found ]] || die "$workflow was dispatched with request $nonce, but no run carries it yet. Run the same command again; it looks for that run before dispatching again: $(job_command)"
  IFS=$'\t' read -r id sha <<<"$found"
  record_run "$prefix" "$commit" "$id" "$sha"
}

# <commit>, then each first parent while the commit above it changed only
# CI_IGNORED paths (each the same path exactly; a rename counts as both of
# its paths), one per line: the commits whose CI run speaks for
# <commit>, since a push of only those paths runs none. A commit whose
# changes cannot be read, or that changed nothing, ends the chain.
ci_chain() { # <commit>
  local c=$1 names name ignored parent steps=0 kept
  local -a changed=() ignored_list=()
  IFS=' ' read -r -a ignored_list <<<"$CI_IGNORED"
  printf '%s\n' "$c"
  while ((steps < CI_CHAIN_MAX)); do
    if ! names=$(git diff --no-renames --name-only "$c~1" "$c" 2>/dev/null); then
      return 0
    fi
    [[ -n $names ]] || return 0
    mapfile -t changed <<<"$names"
    for name in "${changed[@]}"; do
      kept=no
      for ignored in "${ignored_list[@]}"; do
        if [[ $name == "$ignored" ]]; then
          kept=yes
        fi
      done
      [[ $kept == yes ]] || return 0
    done
    if ! parent=$(git rev-parse "$c~1" 2>/dev/null); then
      return 0
    fi
    [[ $parent =~ ^[0-9a-f]{40}$ ]] || return 0
    printf '%s\n' "$parent"
    c=$parent
    steps=$((steps + 1))
  done
}

run_attempt() { # <run> -> the number of its latest attempt
  local json attempt
  json=$(gh run view "$1" -R "$REPO" --json attempt) || die "cannot read CI run $1"
  attempt=$(jq -r '.attempt // "" | tostring' <<<"$json") || die "cannot read CI run $1"
  [[ $attempt =~ ^[1-9][0-9]*$ ]] || die "CI run $1 reports no run attempt"
  printf '%s\n' "$attempt"
}

# GitHub can still report the failed first attempt for a moment after a
# re-run is asked for, so its result is not read until the second one shows.
rerun_failed_ci() { # <run>
  local deadline attempt polls=0
  note "CI run $1 failed; re-running its failed jobs once"
  gh run rerun "$1" -R "$REPO" --failed >&2 ||
    die "cannot re-run the failed jobs of CI run $1; run the same command again: $(job_command)"
  deadline=$(($(date +%s) + WAIT_CI_START * 60))
  while :; do
    attempt=$(run_attempt "$1")
    if ((attempt > 1)); then
      return 0
    fi
    polls=$((polls + 1))
    if [[ -n $MAX_POLLS ]] && ((polls >= MAX_POLLS)); then
      deadline=0
    fi
    if (($(date +%s) >= deadline)); then
      die "the re-run of CI run $1 has not started; run the same command again: $(job_command)"
    fi
    sleep "$POLL_SECONDS"
  done
}

# The newest push run on the first commit of <commit>'s chain that has one
# must succeed; a failed first attempt is re-run once. A push's CI run can take a while to be listed, so its absence
# is polled for a bounded time before the command stops.
wait_ci_green() { # <commit>
  local commit=$1 chain json found id at conclusion attempt deadline polls=0
  chain=$(ci_chain "$commit")
  deadline=$(($(date +%s) + WAIT_CI_START * 60))
  while :; do
    json=$(gh run list -R "$REPO" --workflow "$CI_WORKFLOW" --branch main --event push -L 20 \
      --json databaseId,headSha,createdAt) || die 'cannot list the CI runs'
    found=$(jq -r --arg chain "$chain" '
      . as $runs
      | first(($chain | split("\n") | map(select(length > 0)))[] as $sha
          | [$runs[] | select(.headSha == $sha)] | select(length > 0)
          | sort_by(.createdAt, .databaseId) | last | "\(.databaseId)\t\(.headSha)") // ""' \
      <<<"$json") || die 'cannot read the CI runs'
    if [[ -n $found ]]; then
      break
    fi
    polls=$((polls + 1))
    if [[ -n $MAX_POLLS ]] && ((polls >= MAX_POLLS)); then
      deadline=0
    fi
    if (($(date +%s) >= deadline)); then
      die "no CI run on main for $commit after $WAIT_CI_START minutes; run the same command again once CI has started: $(job_command)"
    fi
    note "waiting for the CI run on main for $commit to start"
    sleep "$POLL_SECONDS"
  done
  IFS=$'\t' read -r id at <<<"$found"
  [[ $id =~ ^[1-9][0-9]*$ ]] || die "the CI run list holds a bad id: $id"
  if [[ $at != "$commit" ]]; then
    note "main's head $commit changed only the catalog files since $at; CI run $id there speaks for it"
  fi
  conclusion=$(wait_run "$id" CI "$at" "$WAIT_CI")
  if [[ $conclusion == failure ]]; then
    attempt=$(run_attempt "$id")
    if ((attempt == 1)); then
      rerun_failed_ci "$id"
      conclusion=$(wait_run "$id" CI "$at" "$WAIT_CI")
    fi
  fi
  [[ $conclusion == success ]] || die "CI run $id at $at ended with $conclusion; fix main first"
}

check_publish_gate() {
  local json enabled gate reviewers
  json=$(gh api "repos/$REPO/immutable-releases") || die 'cannot read the release immutability setting'
  enabled=$(jq -r '.enabled // false | tostring' <<<"$json") || die 'cannot read the release immutability setting'
  [[ $enabled == true ]] || die 'release immutability is not enabled'
  gate=$(gh variable get RELEASE_GATE -e release -R "$REPO") || die 'cannot read RELEASE_GATE in the release environment'
  [[ $gate == armed ]] || die 'the release environment does not hold RELEASE_GATE=armed'
  # D27: publishing runs with no approval click, so a required reviewer
  # would stall the publish job for its whole timeout.
  json=$(gh api "repos/$REPO/environments/release") || die 'cannot read the release environment'
  reviewers=$(jq -r '[.protection_rules[]? | select(.type == "required_reviewers") | .reviewers[]?] | length' \
    <<<"$json") || die 'cannot read the release environment'
  [[ $reviewers == 0 ]] || die 'the release environment still requires approval (D27 removed it); remove its required reviewer in GitHub Settings > Environments > release, or publishing will stall'
}

fetch_served() { # <dest>
  rm -f -- "$1" || die "cannot clear $1"
  gh release download "$CATALOG_TAG" -R "$REPO" -p catalog-v1.json -O "$1" >&2 || die 'cannot download the published catalog'
  [[ -s $1 ]] || die 'the published catalog is empty'
}

# Whether the catalog release serves its catalog asset: "present" or
# "absent". A read only, so a missing asset is told apart from a failed read.
# A failed upload can leave an empty asset in state "starter", which serves
# nothing, so only an "uploaded" asset counts.
catalog_asset() {
  local json count
  json=$(gh api "repos/$REPO/releases/tags/$CATALOG_TAG") || die "cannot read the release $CATALOG_TAG"
  count=$(jq -r '.assets | if type == "array"
      then [.[] | select(.name == "catalog-v1.json" and .state == "uploaded")] | length
      else "none" end' \
    <<<"$json") || die "cannot read the assets of the release $CATALOG_TAG"
  case $count in
    0) printf 'absent\n' ;;
    1) printf 'present\n' ;;
    *) die "cannot read the assets of the release $CATALOG_TAG" ;;
  esac
}

# The active platforms of a runtime, from catalog/platforms.json (D37);
# build/platforms.sh is its one reader and fails on a missing or broken file.
runtime_platforms() { # <name> -> <os>-<cpu> per line
  local out
  out=$(bash build/platforms.sh runtime "$1") ||
    die "cannot read the active $1 platforms from catalog/platforms.json (build/platforms.sh runtime $1)"
  printf '%s\n' "$out"
}

# Every platform a runtime is built for, paused ones included, from
# build/platforms.sh's table. Releases built while an OS was active keep its
# archive.
known_platforms() { # <name> -> <os>-<cpu> per line
  local out
  out=$(bash build/platforms.sh known "$1") ||
    die "cannot read the platforms ${1:-none} is built for (build/platforms.sh known ${1:-none})"
  printf '%s\n' "$out"
}

# The OS ids of the job's platforms, space-separated, as the PHP build's
# `oses` input takes them.
dispatch_oses() {
  local p oses=''
  local -a list=()
  mapfile -t list <<<"$PLATFORMS"
  for p in "${list[@]}"; do
    oses+="${oses:+ }${p%-*}"
  done
  printf '%s\n' "$oses"
}

# The platform of each archive of <tag> in <dir>, sorted, one per line. An
# archive must be named <tag>-<os>-<cpu>.tar.gz.
archive_platforms() { # <dir> <tag>
  local f name sorted
  local -a found=()
  for f in "$1"/*.tar.gz; do
    [[ -f $f ]] || continue
    name=${f##*/}
    [[ $name == "$2-"*.tar.gz ]] || die "$name is not an archive of $2"
    name=${name#"$2"-}
    found+=("${name%.tar.gz}")
  done
  ((${#found[@]} > 0)) || die "$2 holds no archives"
  sorted=$(printf '%s\n' "${found[@]}" | LC_ALL=C sort) || die "cannot sort the archives of $2"
  printf '%s\n' "$sorted"
}

# The job's new release holds exactly the job's active platforms. A release
# already in the catalog keeps the archives it was published with: one or
# more (archive_platforms), each one its runtime is built for, so editing the
# switch never strands it (D37). Its entry must also stay the published one
# (step_catalog_prepare).
check_release_platforms() { # <tag> <platforms, one per line> <new tag or ''>
  local tag=$1 name=${1%%-*} known want p
  local -a have=()
  if [[ $tag == "$3" ]]; then
    want=$(LC_ALL=C sort <<<"$PLATFORMS") || die 'cannot sort the active platforms'
    [[ $2 == "$want" ]] ||
      die "release $tag holds ${2//$'\n'/, }, not exactly the active platforms of catalog/platforms.json: ${want//$'\n'/, }"
    return 0
  fi
  known=$(known_platforms "$name")
  mapfile -t have <<<"$2"
  for p in "${have[@]}"; do
    [[ $'\n'$known$'\n' == *$'\n'"$p"$'\n'* ]] || die "release $tag holds a $p archive, a platform $name is not built for"
  done
}

# The payload check's platform sets, as "<os>/<cpu>": every platform each
# runtime is built for, and the job's active ones for its new release.
platform_rules() { # <tag>... -> {known: {"<name>": [...]}, active: [...]}
  local t known rules
  rules=$(jq -nc --arg active "$PLATFORMS" '
    {known: {}, active: ($active | split("\n") | map(select(length > 0) | sub("-"; "/")))}') ||
    die 'cannot build the platform rules'
  for t in "$@"; do
    known=$(known_platforms "${t%%-*}")
    rules=$(jq -c --arg name "${t%%-*}" --arg known "$known" '
      .known += {($name): ($known | split("\n") | map(select(length > 0) | sub("-"; "/")))}' <<<"$rules") ||
      die 'cannot build the platform rules'
  done
  printf '%s\n' "$rules"
}

archive_hashes() { # <dir> -> "<sha256>  <file>" per archive, sorted
  local out sorted
  out=$(cd -- "$1" && sha256sum -- *.tar.gz) || die "cannot hash the archives in $1"
  sorted=$(LC_ALL=C sort <<<"$out") || die "cannot hash the archives in $1"
  printf '%s\n' "$sorted"
}

# What GitHub holds for this job's tag: "none", "draft <ids>" or
# "published". Published means not a draft, its tag at the build commit,
# and archives byte for byte the candidate's; anything else published is
# refused. A leftover immutable-release draft may carry a temporary tag, so
# drafts also match by the title the publish workflow gives them.
release_verdict() {
  local tag version commit releases published draft ref sha dir hashes want
  tag=$(field tag)
  version=$(field runtime_version)
  commit=$(field build_commit)
  releases=$(gh api --paginate "repos/$REPO/releases?per_page=100") || die 'cannot list the releases'
  published=$(jq -rs --arg tag "$tag" \
    '[.[][] | select(.tag_name == $tag and (.draft | not))] | length' <<<"$releases") || die 'cannot read the releases'
  draft=$(jq -rs --arg tag "$tag" --arg title "$TITLE $version" \
    '[.[][] | select(.draft and (.tag_name == $tag or .name == $title)) | .id | tostring] | join(" ")' \
    <<<"$releases") || die 'cannot read the releases'
  if [[ $published == 0 && -z $draft ]]; then
    printf 'none\n'
    return 0
  fi
  if [[ $published == 0 ]]; then
    printf 'draft %s\n' "$draft"
    return 0
  fi
  [[ $published == 1 ]] || die "GitHub lists $published published releases for $tag"
  ref=$(gh api "repos/$REPO/git/ref/tags/$tag") || die "release $tag is published, but its tag cannot be read"
  sha=$(jq -r 'if .object.type == "commit" then .object.sha else "" end' <<<"$ref") || die "cannot read the tag $tag"
  [[ $sha == "$commit" ]] || die "release $tag is published, but its tag points at ${sha:-no commit}, not the build commit $commit; stop and check GitHub"
  dir="$WORK/published"
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  gh release download "$tag" -R "$REPO" -p '*.tar.gz' -D "$dir" >&2 || die "cannot download release $tag"
  hashes=$(archive_hashes "$dir")
  want=$(field candidate_hashes)
  [[ $hashes == "$want" ]] || die "release $tag is published, but its archives differ from this job's candidate; stop and check GitHub"
  printf 'published\n'
}

check_candidate_age() {
  local created epoch run
  created=$(field build_created_at)
  run=$(field build_run_id)
  epoch=$(parse_date "$created")
  (($(date +%s) - epoch <= MAX_CANDIDATE_AGE_DAYS * 86400)) ||
    die "the candidate from build run $run was created $created, more than $MAX_CANDIDATE_AGE_DAYS days ago. Run: $(job_command) --restart"
}

# Downloads the build's release set into a fresh folder. It must hold
# exactly one folder, the job's own tag, whose files match its SHA256SUMS.
fetch_candidate() { # <run>
  local run=$1 tag json attempt created artifact dir entries hashes found want
  tag=$(field tag)
  json=$(gh run view "$run" -R "$REPO" --json attempt,createdAt) || die "cannot read build run $run"
  attempt=$(jq -r '.attempt // "" | tostring' <<<"$json") || die "cannot read build run $run"
  created=$(jq -r '.createdAt // ""' <<<"$json") || die "cannot read build run $run"
  [[ $attempt =~ ^[1-9][0-9]*$ ]] || die "build run $run has no run attempt"
  [[ $created =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]] || die "build run $run has no creation time"
  case $KIND in
    php) artifact='release-set' ;;
    *) artifact="$KIND-release-set-$attempt" ;;
  esac
  dir="$WORK/candidate"
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  gh run download "$run" -R "$REPO" -n "$artifact" -D "$dir" >&2 || die "cannot download $artifact from build run $run"
  entries=$(ls -A -- "$dir") || die "cannot read $dir"
  [[ $entries == "$tag" ]] || die "the candidate must hold exactly one folder, $tag; it holds: ${entries//$'\n'/ }"
  [[ -d $dir/$tag && ! -L $dir/$tag ]] || die "the candidate's $tag is not a folder"
  (cd -- "$dir/$tag" && sha256sum -c SHA256SUMS) >&2 || die "the candidate's files do not match its SHA256SUMS"
  # A new release holds exactly the platforms active now; only releases
  # already published keep the archives of a paused OS.
  found=$(archive_platforms "$dir/$tag" "$tag")
  want=$(LC_ALL=C sort <<<"$PLATFORMS") || die 'cannot sort the active platforms'
  [[ $found == "$want" ]] ||
    die "the candidate holds ${found//$'\n'/, }, not exactly the active platforms of catalog/platforms.json: ${want//$'\n'/, }"
  hashes=$(archive_hashes "$dir/$tag")
  set_fields candidate_hashes "$hashes" build_created_at "$created" build_attempt "$attempt"
}

# Each release, downloaded into one folder per tag, must pass
# check_release_platforms, each archive attested by the workflow that
# published it.
fetch_releases() { # <new tag or ''> <tag>...
  local dir="$WORK/releases" new=$1 t f signer found
  shift
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  for t in "$@"; do
    case $t in
      php-*) signer='php-publish.yml' ;;
      nginx-*) signer='nginx-publish.yml' ;;
      mysql-*) signer='mysql-publish.yml' ;;
      valkey-*) signer='valkey-publish.yml' ;;
      postgresql-*) signer='postgresql-publish.yml' ;;
      # The shared repack pair publishes every repacked runtime.
      mailpit-* | composer-* | phpmyadmin-* | adminer-* | node-*) signer='repack-publish.yml' ;;
      *) die "unknown runtime in the catalog: $t" ;;
    esac
    gh release download "$t" -R "$REPO" -D "$dir/$t" >&2 || die "cannot download release $t"
    found=$(archive_platforms "$dir/$t" "$t")
    check_release_platforms "$t" "$found" "$new"
    for f in "$dir/$t"/*.tar.gz; do
      gh attestation verify "$f" --repo "$REPO" --signer-workflow "$REPO/.github/workflows/$signer" --source-ref refs/heads/main >&2 ||
        die "the attestation of ${f##*/} does not verify against $signer"
    done
  done
}

# An inherited CARGO_TARGET_DIR would build somewhere else and leave a stale
# ck-release at $CK.
build_ck() {
  cargo build -q --locked -p ck-release --target-dir "$ROOT/target" || die 'cannot build ck-release'
  [[ -x $CK ]] || die "no ck-release at $CK"
}

# The version a runtime job releases now: PHP's from the lock, a Node
# major's from build/node/lines/<major>, the others' from
# build/<name>/version. Needs a built ck-release for PHP.
target_version() {
  local info version
  case $KIND in
    php)
      info=$("$CK" lock line "$LINE") || die "cannot read PHP $LINE from the lock"
      version=$(awk -F '\t' '$1 == "version" { print $2 }' <<<"$info") || die "cannot read PHP $LINE from the lock"
      ;;
    node)
      [[ -f build/node/lines/$LINE ]] || die "Node $LINE is not a major we build: no build/node/lines/$LINE"
      version=$(cat -- "build/node/lines/$LINE") || die "cannot read build/node/lines/$LINE"
      ;;
    *)
      version=$(cat -- "build/$KIND/version") || die "cannot read build/$KIND/version"
      ;;
  esac
  [[ $version =~ $VERSION_RE ]] || die "$KIND version is not a release version: ${version:-none}"
  printf '%s\n' "$version"
}

# The tag, its notes and its line, all known before anything is dispatched.
check_target() {
  local version tag oses
  if [[ $KIND == php ]]; then
    oses=$(dispatch_oses)
    bash build/php/plan-matrix.sh workflow_dispatch "$LINE" "$oses" true >/dev/null ||
      die "PHP $LINE cannot be released on $oses: a clean build takes one line of catalog/php-lines.json that is not CI-only and is built for every active platform"
  fi
  version=$(target_version)
  if [[ $KIND == php && $version != "$LINE".* ]]; then
    die "the lock's PHP $LINE version is $version"
  fi
  if [[ $KIND == node && $version != "$LINE".* ]]; then
    die "build/node/lines/$LINE holds Node $version, not a $LINE.x version"
  fi
  tag="$KIND-$version"
  [[ -f $NOTES_DIR/$tag.txt ]] || die "no release notes for $tag: write $NOTES_DIR/$tag.txt ($NOTES_DIR/README.md), commit it, then run: $(job_command)"
  "$CK" notes check "$NOTES_DIR" >&2 || die "the release notes in $NOTES_DIR do not pass ck-release notes check"
  set_fields tag "$tag" runtime_version "$version" summary "$KIND $version"
  if [[ $KIND == php ]]; then
    check_backports
  fi
}

lock_line_field() { # <lock line output> <key> -> its value; dies when absent
  local value
  value=$(awk -F '\t' -v key="$2" '$1 == key { print $2; found = 1 } END { exit !found }' <<<"$1") ||
    die "ck-release lock line $LINE gives no $2"
  printf '%s\n' "$value"
}

# An end-of-life line's security branch as it is now, read from Remi's
# repository (build/php/refresh-pins.sh php-patches-head, read-only): a
# release from a pin the branch has moved past, or with no pin while the
# branch exists, would ship without fixes Remi has since backported.
# --allow-stale-backports releases anyway and records why in the job.
check_backports() {
  local info source branch commit head want problem=''
  info=$("$CK" lock line "$LINE") || die "cannot read PHP $LINE from the lock"
  source=$(lock_line_field "$info" patch_source)
  [[ $source != none ]] || return 0
  branch=$(lock_line_field "$info" backports_branch)
  commit=$(lock_line_field "$info" backports_commit)
  want="PHP-$LINE-security-backports"
  head=$(bash "$ROOT/build/php/refresh-pins.sh" php-patches-head "$LINE") ||
    die "cannot read Remi's $want branch (bash build/php/refresh-pins.sh php-patches-head $LINE)"
  if [[ $branch == none ]]; then
    if [[ -n $head ]]; then
      problem="Remi's php-src-security now has $want (head $head), and PHP $LINE has no backports pin: set \"branch\": \"$want\" for $LINE in catalog/php-lines.json, then run build/php/refresh-pins.sh php-patches $LINE --commit <the reviewed head> --ids <file or URL>"
    fi
  elif [[ -z $head ]]; then
    problem="Remi's php-src-security no longer has $branch, which PHP $LINE's backports are pinned from (commit $commit): find out why, then run build/php/refresh-pins.sh php-patches $LINE"
  elif [[ $head != "$commit" ]]; then
    problem="the head of Remi's $branch is $head, and PHP $LINE's backports are pinned at $commit: review the new head, then run build/php/refresh-pins.sh php-patches $LINE --commit $head --ids <file or URL>"
  fi
  if [[ -z $problem ]]; then
    if [[ -n $STALE_BACKPORTS_REASON ]]; then
      note "PHP $LINE's backports match Remi's branch; --allow-stale-backports is not needed"
    fi
    return 0
  fi
  [[ -n $STALE_BACKPORTS_REASON ]] ||
    die "$problem. Commit the refreshed pin, then run: $(job_command) (or release anyway with --allow-stale-backports \"<reason>\")"
  note "WARNING: $problem"
  note "releasing anyway (--allow-stale-backports): $STALE_BACKPORTS_REASON"
  set_fields stale_backports "$problem" stale_backports_reason "$STALE_BACKPORTS_REASON"
}

check_tag_unused() {
  local tag version releases count refs
  tag=$(field tag)
  version=$(field runtime_version)
  releases=$(gh api --paginate "repos/$REPO/releases?per_page=100") || die 'cannot list the releases'
  count=$(jq -rs --arg tag "$tag" --arg title "$TITLE $version" \
    '[.[][] | select(.tag_name == $tag or .name == $title)] | length' <<<"$releases") || die 'cannot read the releases'
  [[ $count == 0 ]] || die "a release or draft for $tag already exists; a new build needs a new version (ck-release version next prints one)"
  refs=$(gh api "repos/$REPO/git/matching-refs/tags/$tag") || die 'cannot list the tags'
  count=$(jq -r --arg ref "refs/tags/$tag" '[.[] | select(.ref == $ref)] | length' <<<"$refs") || die 'cannot read the tags'
  [[ $count == 0 ]] || die "a tag $tag already exists"
}

check_not_in_catalog() {
  local tag served listed
  tag=$(field tag)
  served="$WORK/served.json"
  fetch_served "$served"
  listed=$(jq -r --arg tag "$tag" \
    '.payload | @base64d | fromjson | any(.runtimes[]; "\(.name)-\(.version)" == $tag)' \
    "$served") || die 'cannot read the published catalog'
  [[ $listed == false ]] || die "$tag is already in the published catalog"
}

# Whether <name> <version> may go into the catalog GitHub serves (D43):
# newer than every version of its line there (not for --restore), and a
# dated build only once the catalog offers an app that reads one. A preview
# of what `ck-release sign` refuses, run before anything is dispatched and
# before the catalog marker is taken, so a refusal never holds the marker
# against the app release that would satisfy it. Fails with ck-release's own
# message on stderr.
version_ready() { # <name> <version> [--restore] -> succeeds or fails
  local served="$WORK/version-served.json" payload="$WORK/version-payload.json"
  # A job resumed past its preflight has not built ck-release in this run.
  build_ck
  fetch_served "$served"
  jq -j '.payload | @base64d' "$served" >"$payload" || die 'cannot read the published catalog'
  "$CK" version check "$@" --catalog "$payload" >&2
}

# The published catalog's payload into $WORK/served-payload.json; prints
# "<name>-<version>" per runtime it lists.
served_payload() {
  local served="$WORK/served.json" list
  fetch_served "$served"
  jq -j '.payload | @base64d' "$served" >"$WORK/served-payload.json" || die 'cannot read the published catalog'
  list=$(jq -r '.runtimes[] | "\(.name)-\(.version)"' "$WORK/served-payload.json") ||
    die 'cannot read the published catalog'
  [[ -n $list ]] || die 'the published catalog lists no runtimes'
  printf '%s\n' "$list"
}

# A withdrawn version must be listed, and the last version of its name (PHP:
# of its line) goes only with --last: the app then offers none at all. So
# does the last one for an active platform, on that platform.
check_withdraw_set() { # <tag> <last> <payload file>
  local tag=$1 last=$2 payload=$3 list t listed=0 same=0 group what active carried p left
  local -a tags=() platforms=()
  list=$(jq -r '.runtimes[] | "\(.name)-\(.version)"' "$payload") || die "cannot read $payload"
  mapfile -t tags <<<"$list"
  case $tag in
    php-*)
      group=${tag#php-}
      group="php-${group%.*}."
      what="PHP ${group#php-}"
      what=${what%.}
      ;;
    # Each Node major is a line of its own.
    node-*)
      group=${tag#node-}
      group="node-${group%%.*}."
      what="Node ${group#node-}"
      what=${what%.}
      ;;
    *)
      group="${tag%%-*}-"
      what=${tag%%-*}
      ;;
  esac
  for t in "${tags[@]}"; do
    if [[ $t == "$tag" ]]; then
      listed=1
    fi
    if [[ $t == "$group"* ]]; then
      same=$((same + 1))
    fi
  done
  ((listed == 1)) || die "$tag is not in the published catalog; there is nothing to withdraw"
  [[ $last != true ]] || return 0
  if ((same == 1)); then
    die "$tag is the last $what version in the published catalog: withdrawing it leaves the app no $what to offer. To withdraw it anyway, run: ./release.sh withdraw ${tag%%-*} ${tag#*-} --last"
  fi
  # Only the platforms the tag itself carries: a platform no version carries
  # yet (an OS just brought back) is no reason to refuse. A runtime with no
  # active platform at all has none to count; an unreadable switch still
  # refuses.
  if ! active=$(bash build/platforms.sh runtime "${tag%%-*}" 2>/dev/null); then
    bash build/platforms.sh active >/dev/null || die 'cannot read catalog/platforms.json (build/platforms.sh active)'
    known_platforms "${tag%%-*}" >/dev/null
    active=''
  fi
  carried=$(jq -r --arg tag "$tag" \
    '.runtimes[] | select("\(.name)-\(.version)" == $tag) | .artifacts[] | "\(.os)-\(.arch)"' \
    "$payload") || die "cannot read $payload"
  mapfile -t platforms <<<"$carried"
  for p in "${platforms[@]}"; do
    [[ $'\n'$active$'\n' == *$'\n'"$p"$'\n'* ]] || continue
    left=$(jq -r --arg tag "$tag" --arg group "$group" --arg p "$p" '
      [.runtimes[] | "\(.name)-\(.version)" as $t
        | select(($t | startswith($group)) and $t != $tag and any(.artifacts[]; "\(.os)-\(.arch)" == $p))]
      | length' "$payload") || die "cannot read $payload"
    if [[ $left == 0 ]]; then
      die "withdrawing $tag leaves no $what version for $p, a platform catalog/platforms.json has active: the app there offers no $what. To withdraw it anyway, run: ./release.sh withdraw ${tag%%-*} ${tag#*-} --last"
    fi
  done
}

check_withdraw() {
  local tag listed dated
  served_payload >/dev/null
  if [[ $TARGET_NAME == app ]]; then
    listed=$(jq -r '.app.version // ""' "$WORK/served-payload.json") || die 'cannot read the published catalog'
    [[ $listed == "$TARGET_VERSION" ]] ||
      die "CK Dev $TARGET_VERSION is not the app entry of the published catalog (it offers ${listed:-none}); there is nothing to withdraw"
    # A warning, not a refusal: the guard only stops the first dated build.
    # A dated build part starts with its date's digits, a ck build with "ck".
    dated=$(jq -r '[.runtimes[] | select(.version | test("\\A[^-]+-[0123456789]")) | "\(.name)-\(.version)"]
      | join(", ")' "$WORK/served-payload.json") || die 'cannot read the published catalog'
    if [[ -n $dated ]]; then
      note "warning: the catalog lists dated builds ($dated). Without an app entry, apps older than 1.0.0 get no update offer and cannot read those builds"
    fi
    set_fields tag "v$TARGET_VERSION" summary "withdraw app $TARGET_VERSION"
    return 0
  fi
  tag="$TARGET_NAME-$TARGET_VERSION"
  check_withdraw_set "$tag" "$LAST" "$WORK/served-payload.json"
  set_fields tag "$tag" last "$LAST" summary "withdraw $TARGET_NAME $TARGET_VERSION"
}

# The archives (url, sha256 and size, sorted by url) that the newest signed
# catalog committed on main listed for <tag>, or nothing when none did. Every
# signed catalog is committed, so main's history of the envelope is the list
# of everything ever signed. An envelope that does not verify under the
# compiled keys, or has expired, does not count.
signed_listing() { # <tag>
  local tag=$1 commits c file entry
  local -a list=()
  commits=$(git log --full-history --format=%H -- catalog/catalog-v1.json) || die 'cannot read the history of catalog/catalog-v1.json'
  mapfile -t list <<<"$commits"
  file="$WORK/historic.json"
  for c in "${list[@]}"; do
    [[ $c =~ ^[0-9a-f]{40}$ ]] || continue
    # A commit that deleted the file has nothing to read.
    if ! git show "$c:catalog/catalog-v1.json" >"$file" 2>/dev/null; then
      continue
    fi
    if ! "$CK" verify "$file" >/dev/null 2>&1; then
      continue
    fi
    entry=$(jq -c --arg tag "$tag" '.payload | @base64d | fromjson
      | [.runtimes[] | select("\(.name)-\(.version)" == $tag)]
      | if length == 1 then .[0].artifacts | map({url, sha256, size}) | sort_by(.url) else empty end' \
      "$file") || die "cannot read catalog/catalog-v1.json at $c"
    if [[ -n $entry ]]; then
      rm -f -- "$file"
      printf '%s\n' "$entry"
      return 0
    fi
  done
  rm -f -- "$file"
}

# A restored version comes from its release, still published (D25): one
# release of that tag, not a draft, its tag at a commit. A signed catalog
# committed on main must have listed it, and the catalog prepare holds its
# rebuilt entry to that listing. Its archives are attested and hashed with
# the rest of the set when the catalog is prepared.
check_restore() {
  local tag list t releases published ref sha file owner listing
  local -a listed=()
  tag="$TARGET_NAME-$TARGET_VERSION"
  list=$(served_payload)
  mapfile -t listed <<<"$list"
  for t in "${listed[@]}"; do
    [[ $t != "$tag" ]] || die "$tag is in the published catalog already; there is nothing to restore"
  done
  # A release a runtime job is still taking into the catalog is that job's.
  for file in "$JOBS_DIR"/*.json; do
    [[ -f $file ]] || continue
    owner=$(jq -r --arg tag "$tag" \
      'if (.kind | IN("php", "nginx", "mysql", "valkey", "mailpit", "composer", "phpmyadmin", "adminer", "node", "postgresql")) and .tag == $tag and .phase != "done" then .job else "" end' \
      "$file") || die "cannot read $file"
    [[ -z $owner ]] || die "job $owner is still releasing $tag; finish it with its own command instead of a restore"
  done
  releases=$(gh api --paginate "repos/$REPO/releases?per_page=100") || die 'cannot list the releases'
  published=$(jq -rs --arg tag "$tag" '[.[][] | select(.tag_name == $tag and (.draft | not))] | length' \
    <<<"$releases") || die 'cannot read the releases'
  [[ $published == 1 ]] || die "$tag has no published release to restore from (found $published); a restore never builds or publishes"
  ref=$(gh api "repos/$REPO/git/ref/tags/$tag") || die "release $tag is published, but its tag cannot be read"
  sha=$(jq -r 'if .object.type == "commit" then .object.sha else "" end' <<<"$ref") || die "cannot read the tag $tag"
  [[ $sha =~ ^[0-9a-f]{40}$ ]] || die "the tag $tag does not point at a commit"
  listing=$(signed_listing "$tag")
  [[ -n $listing ]] ||
    die "$tag was never listed by a signed catalog committed on main that still verifies (catalogs expire after 90 days); a restore brings back only what one listed. Release it as a new version instead"
  version_ready "$TARGET_NAME" "$TARGET_VERSION" --restore ||
    die "$tag cannot be restored yet (see above); run $(job_command) once the catalog can take it"
  set_fields tag "$tag" summary "restore $TARGET_NAME $TARGET_VERSION"
}

# The app's version, as the deb gets it: the workspace version in Cargo.toml.
workspace_version() {
  local version
  version=$(awk '
    /^\[/ { section = $0; next }
    section == "[workspace.package]" && /^version[[:space:]]*=/ {
      sub(/^version[[:space:]]*=[[:space:]]*"/, ""); sub(/"[[:space:]]*$/, ""); print
    }' Cargo.toml) || die 'cannot read Cargo.toml'
  [[ $version =~ $APP_VERSION_RE ]] ||
    die "the workspace version in Cargo.toml is not one plain x.y.z version: ${version:-none}"
  printf '%s\n' "$version"
}

# The draft's title for a plain x.y.z version, as build/deb/release-draft.sh
# writes it (1.0.1 -> CK Dev 1.0.1).
app_title() { # <version>
  printf 'CK Dev %s\n' "$1"
}

# As build/deb/release-draft.sh's preflight: no release v<version>, no draft
# of that tag or title, and no tag, so the build is not wasted.
check_app_tag_unused() {
  local tag title releases count refs
  tag=$(field app_tag)
  title=$(app_title "$(field app_version)")
  releases=$(gh api --paginate "repos/$REPO/releases?per_page=100") || die 'cannot list the releases'
  count=$(jq -rs --arg tag "$tag" --arg title "$title" \
    '[.[][] | select(.tag_name == $tag or (.draft and .name == $title))] | length' <<<"$releases") ||
    die 'cannot read the releases'
  [[ $count == 0 ]] || die "a release or draft for $tag already exists; app releases are never replaced. Raise the version in Cargo.toml, or delete a leftover draft by hand in GitHub Releases while it still says Draft"
  refs=$(gh api "repos/$REPO/git/matching-refs/tags/$tag") || die 'cannot list the tags'
  count=$(jq -r --arg ref "refs/tags/$tag" \
    'if type == "array" then [.[] | select(.ref == $ref)] | length else "unreadable" end' <<<"$refs") ||
    die 'cannot read the tags'
  [[ $count == 0 ]] || die "a tag $tag already exists, or its absence cannot be confirmed"
}

# One look at the finished run -> "<attempt>\t<deb>\t<install>\t<draft>",
# each the conclusion of the one job of that name ("missing" or "duplicate"
# otherwise).
desktop_jobs() { # <run>
  local json line
  json=$(gh run view "$1" -R "$REPO" --json attempt,jobs) || die "cannot read the jobs of Desktop build run $1"
  line=$(jq -r --arg deb "$JOB_DEB" --arg install "$JOB_INSTALL" --arg draft "$JOB_DRAFT" '
    def result($name): [(.jobs // [])[] | select(.name == $name)]
      | if length == 1 then (.[0].conclusion // "" | if . == "" then "-" else . end)
        elif length == 0 then "missing" else "duplicate" end;
    [(.attempt // "" | tostring | if . == "" then "-" else . end),
     result($deb), result($install), result($draft)] | @tsv' <<<"$json") ||
    die "cannot read the jobs of Desktop build run $1"
  printf '%s\n' "$line"
}

# The artifact, in a fresh folder: exactly the deb of this version.
fetch_deb() { # <run>
  local run=$1 version deb dir entries sha
  version=$(field app_version)
  deb="ck-dev_${version}_amd64.deb"
  dir="$WORK/artifact"
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  gh run download "$run" -R "$REPO" -n "$DESKTOP_ARTIFACT" -D "$dir" >&2 ||
    die "cannot download $DESKTOP_ARTIFACT from Desktop build run $run"
  entries=$(ls -A -- "$dir") || die "cannot read $dir"
  [[ $entries == "$deb" ]] || die "the $DESKTOP_ARTIFACT artifact must hold exactly $deb; it holds: ${entries//$'\n'/ }"
  [[ -f $dir/$deb && ! -L $dir/$deb ]] || die "the artifact's $deb is not a regular file"
  sha=$(sha256_of "$dir/$deb")
  set_fields deb_file "$deb" deb_sha256 "$sha"
}

# ------------------------------------------------------------ app release

# How <a> stands to <b>, two x.y.z versions: lower, same or higher.
version_order() { # <a> <b>
  local i
  local -a a=() b=()
  IFS=. read -r -a a <<<"$1"
  IFS=. read -r -a b <<<"$2"
  for i in 0 1 2; do
    if ((a[i] < b[i])); then
      printf 'lower\n'
      return 0
    fi
    if ((a[i] > b[i])); then
      printf 'higher\n'
      return 0
    fi
  done
  printf 'same\n'
}

min_sequence_of() { # <file> -> the MIN_SEQUENCE it sets
  local min
  min=$(sed -nE 's/^pub const MIN_SEQUENCE: u64 = ([0-9]+);$/\1/p' "$1") || die "cannot read $1"
  [[ $min =~ ^(0|[1-9][0-9]*)$ ]] || die "cannot find one MIN_SEQUENCE in $1"
  printf '%s\n' "$min"
}

# The workspace members a Cargo.toml lists.
member_count() { # <file>
  local count
  count=$(awk '
    /^\[workspace\]$/ { workspace = 1; next }
    /^\[/ { workspace = 0 }
    workspace && /^members[[:space:]]*=[[:space:]]*\[/ { members = 1 }
    members {
      line = $0
      while (match(line, /"[^"]+"/)) { count++; line = substr(line, RSTART + RLENGTH) }
      if ($0 ~ /\]/) members = 0
    }
    END { print count + 0 }' "$1") || die "cannot read $1"
  printf '%s\n' "$count"
}

# The version commit's three edits, each a copy of the committed file with
# only its own lines changed, so a resumed command writes the same bytes.
# Cargo.toml: the [workspace.package] version line.
toml_with_version() { # <file> <version>
  awk -v version="$2" '
    /^\[/ { section = $0 }
    section == "[workspace.package]" && /^version[[:space:]]*=/ {
      print "version = \"" version "\""; count++; next
    }
    { print }
    END { if (count != 1) exit 3 }' "$1"
}

# Cargo.lock: the version line of each package with no source, which is a
# path package. Every one of them is a workspace member here, and the caller
# checks that exactly one line per member changed.
lock_with_version() { # <file> <old version> <new version>
  awk -v old="$2" -v new="$3" '
    function flush(  i, sourced) {
      sourced = 0
      for (i = 1; i <= n; i++) if (block[i] ~ /^source = /) sourced = 1
      for (i = 1; i <= n; i++) {
        if (package && !sourced && block[i] == "version = \"" old "\"") print "version = \"" new "\""
        else print block[i]
      }
      n = 0
    }
    /^\[\[package\]\]$/ { flush(); package = 1 }
    { block[++n] = $0 }
    END { flush() }' "$1"
}

trust_with_min() { # <file> <sequence>
  awk -v min="$2" '
    /^pub const MIN_SEQUENCE: u64 = [0-9]+;$/ { print "pub const MIN_SEQUENCE: u64 = " min ";"; count++; next }
    { print }
    END { if (count != 1) exit 3 }' "$1"
}

changed_lines() { # <a> <b> -> how many lines differ; -1 when the counts differ
  awk 'NR == FNR { a[FNR] = $0; n = FNR; next }
    { m = FNR; if (a[FNR] != $0) changed++ }
    END { if (n != m) print -1; else print changed + 0 }' "$1" "$2"
}

# Writes <path> as <transform> of its committed copy, after checking that
# exactly <expected> lines change.
# Stages the version commit's copy of <path> in $WORK/bump/<n>, from the
# committed bytes. The working copy must be the committed bytes or that very
# result (a resume), so an unrelated edit is never overwritten.
bump_file() { # <n> <path> <expected changes> <transform> [args...]
  local n=$1 path=$2 expected=$3 transform=$4 base new count
  shift 4
  mkdir -p -- "$WORK/bump" || die "cannot create $WORK/bump"
  base="$WORK/bump/$n.base"
  new="$WORK/bump/$n"
  git show "HEAD:$path" >"$base" || die "cannot read the committed $path"
  "$transform" "$base" "$@" >"$new" || die "cannot find the line to change in the committed $path"
  count=$(changed_lines "$base" "$new")
  [[ $count == "$expected" ]] ||
    die "the version commit would change $count lines of $path, not $expected; nothing was committed. Stop and check $path"
  cmp -s -- "$path" "$base" || cmp -s -- "$path" "$new" ||
    die "$path holds changes of its own besides the version; nothing was changed or committed. Commit or undo them, then run: $(job_command)"
  rm -f -- "$base"
}

# Writes the staged copies over the version files, only once all three
# passed bump_file. Each goes to a temporary file beside its target (with
# the target's mode) and is moved over it only when all three were written,
# so a failed write leaves the originals.
write_bumps() {
  local n
  local -a targets=(Cargo.toml Cargo.lock "$TRUST_RS")
  for n in 0 1 2; do
    if ! { cp -p -- "${targets[n]}" "${targets[n]}.ck-new" &&
      cat -- "$WORK/bump/$((n + 1))" >"${targets[n]}.ck-new"; }; then
      rm -f -- "${targets[0]}.ck-new" "${targets[1]}.ck-new" "${targets[2]}.ck-new"
      die "cannot write ${targets[n]}; nothing was changed"
    fi
  done
  for n in 0 1 2; do
    mv -f -- "${targets[n]}.ck-new" "${targets[n]}" || die "cannot replace ${targets[n]}"
  done
  rm -rf -- "$WORK/bump"
}

# Only the version files may be changed.
check_bump_status() {
  local status line
  local -a lines=()
  status=$(git status --porcelain) || die 'cannot read the checkout status'
  [[ -n $status ]] || return 0
  mapfile -t lines <<<"$status"
  for line in "${lines[@]}"; do
    case $line in
      ' M Cargo.toml' | 'M  Cargo.toml' | 'MM Cargo.toml' | ' M Cargo.lock' | 'M  Cargo.lock' | 'MM Cargo.lock' | \
        " M $TRUST_RS" | "M  $TRUST_RS" | "MM $TRUST_RS") ;;
      *)
        die "the checkout holds other changes than the version files (Cargo.toml, Cargo.lock, $TRUST_RS); nothing was committed:
$status"
        ;;
    esac
  done
}

# The app's own release, as `gh release download` writes it, in
# $WORK/app/v<version>: outside the runtime releases, as ck-release takes
# it. Its deb must be attested by the app's build.
fetch_app() { # <version>
  local version=$1 tag="v$1" dir="$WORK/app" deb
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  gh release download "$tag" -R "$REPO" -D "$dir/$tag" >&2 || die "cannot download release $tag"
  deb="$dir/$tag/ck-dev_${version}_amd64.deb"
  [[ -f $deb && ! -L $deb ]] || die "release $tag holds no ck-dev_${version}_amd64.deb"
  gh attestation verify "$deb" --repo "$REPO" --signer-workflow "$REPO/.github/workflows/$DESKTOP_WORKFLOW" --source-ref refs/heads/main >&2 ||
    die "the attestation of ${deb##*/} does not verify against $DESKTOP_WORKFLOW"
}

# A release's assets as one line: what changes when any is replaced.
asset_signature() { # <release json>
  local sig
  sig=$(jq -r '[.assets[]? | "\(.id) \(.name) \(.state) \(.digest)"] | sort | join(",")' <<<"$1") ||
    die 'cannot read the assets of the release'
  printf '%s\n' "$sig"
}

# The app release's two assets, downloaded by id into <dir>: exactly the deb
# and SHA256SUMS, each matching the digest GitHub reports, the sums matching
# the deb, the deb byte for byte the build artifact and attested by the
# app's build.
check_app_assets() { # <release json> <dir>
  local release=$1 dir=$2 id deb want count rows asset_id asset_name asset_state digest hash sums
  id=$(jq -r '.id // "" | tostring' <<<"$release") || die 'cannot read the release'
  deb=$(field deb_file)
  want=$(field deb_sha256)
  count=$(jq -r '.assets | if type == "array" then length else "none" end' <<<"$release") ||
    die "cannot read the assets of release $id"
  [[ $count == 2 ]] || die "release $id must hold exactly two assets, $deb and SHA256SUMS; it holds $count"
  rows=$(jq -r '.assets[] | [(.id // "" | tostring), (.name // ""), (.state // ""), (.digest // "")]
    | map(if . == "" then "-" else . end) | @tsv' \
    <<<"$release") || die "cannot read the assets of release $id"
  rm -rf -- "$dir" || die "cannot clear $dir"
  mkdir -p -- "$dir" || die "cannot create $dir"
  while IFS=$'\t' read -r asset_id asset_name asset_state digest; do
    [[ $asset_id =~ ^[1-9][0-9]*$ && ($asset_name == "$deb" || $asset_name == SHA256SUMS) && ! -e $dir/$asset_name ]] ||
      die "release $id holds an unexpected or duplicate asset: ${asset_name:-unnamed}"
    [[ $asset_state == uploaded ]] || die "the asset $asset_name of release $id is $asset_state, not uploaded"
    gh api "repos/$REPO/releases/assets/$asset_id" -H 'Accept: application/octet-stream' >"$dir/$asset_name" ||
      die "cannot download the asset $asset_name of release $id"
    hash=$(sha256_of "$dir/$asset_name")
    [[ $digest == "sha256:$hash" ]] || die "the digest GitHub reports for $asset_name on release $id does not match its bytes"
  done <<<"$rows"
  hash=$(sha256_of "$dir/$deb")
  sums=$(cat -- "$dir/SHA256SUMS") || die "cannot read the SHA256SUMS of release $id"
  [[ $sums == "$hash  $deb" ]] || die "the SHA256SUMS on release $id does not match its deb"
  [[ $hash == "$want" ]] || die "the deb on release $id differs from the build artifact ($hash, not $want)"
  gh attestation verify "$dir/$deb" --repo "$REPO" --signer-workflow "$REPO/.github/workflows/$DESKTOP_WORKFLOW" --source-ref refs/heads/main >&2 ||
    die "the attestation of $deb on release $id does not verify against $DESKTOP_WORKFLOW"
}

# The draft's own fields: still a draft of this run's commit, under this
# version's title, with this tag or a temporary one, in this repository.
check_draft_fields() { # <release json>
  local release=$1 id draft target tag_name name title url tag version commit
  commit=$(field build_commit)
  tag=$(field app_tag)
  version=$(field app_version)
  id=$(jq -r '.id // "" | tostring' <<<"$release") || die 'cannot read the draft'
  [[ $id =~ ^[1-9][0-9]*$ ]] || die 'the draft has no id'
  draft=$(jq -r '.draft | tostring' <<<"$release") || die "cannot read release $id"
  [[ $draft == true ]] || die "release $id, made by this job's build, is not a draft (draft: $draft); stop and check GitHub Releases"
  target=$(jq -r '.target_commitish // ""' <<<"$release") || die "cannot read release $id"
  [[ $target == "$commit" ]] || die "draft $id targets ${target:-nothing}, not the run's commit $commit"
  tag_name=$(jq -r '.tag_name // ""' <<<"$release") || die "cannot read release $id"
  [[ $tag_name == "$tag" || -z $tag_name || $tag_name =~ ^untagged-[0-9a-f]+$ ]] ||
    die "draft $id names the tag $tag_name, not $tag"
  name=$(jq -r '.name // ""' <<<"$release") || die "cannot read release $id"
  title=$(app_title "$version")
  [[ $name == "$title" ]] || die "draft $id is titled ${name:-nothing}, not $title"
  url=$(jq -r '.html_url // ""' <<<"$release") || die "cannot read release $id"
  [[ $url == "https://github.com/$REPO/releases/"* ]] || die "draft $id has no address in $REPO"
}

# The draft is found by this run's marker line (build/deb/release-draft.sh),
# never by its tag, and checked file by file. Only reads: the owner
# publishes it.
check_desktop_draft() {
  local run attempt tag marker releases matches count release id url sig
  run=$(field build_run_id)
  attempt=$(field build_attempt)
  tag=$(field app_tag)
  marker="<!-- ck-dev-app-release:$run/$attempt:$tag -->"
  releases=$(gh api --paginate "repos/$REPO/releases?per_page=100") || die 'cannot list the releases'
  matches=$(jq -cs --arg marker "$marker" \
    '[.[][] | select((.body // "") | split("\n") | any(. == $marker))]' <<<"$releases") ||
    die 'cannot read the releases'
  count=$(jq -r 'length' <<<"$matches") || die 'cannot read the releases'
  [[ $count == 1 ]] || die "exactly one release must carry the marker of Desktop build run $run; found $count. Stop and check GitHub Releases"
  release=$(jq -c '.[0]' <<<"$matches") || die 'cannot read the draft'
  check_draft_fields "$release"
  id=$(jq -r '.id | tostring' <<<"$release") || die 'cannot read the draft'
  url=$(jq -r '.html_url' <<<"$release") || die "cannot read release $id"
  check_app_assets "$release" "$WORK/draft"
  sig=$(asset_signature "$release")
  set_fields draft_id "$id" draft_url "$url" draft_assets "$sig"
}

# The published release, before the catalog takes it: its tag at the build
# commit and its files the checked ones. GitHub's latest release and the
# immutable flag are only reported: the catalog pins the deb's hash either
# way.
check_app_published() { # <release json>
  local release=$1 id tag commit tag_name ref sha immutable latest latest_tag
  tag=$(field app_tag)
  commit=$(field build_commit)
  id=$(jq -r '.id // "" | tostring' <<<"$release") || die 'cannot read the release'
  tag_name=$(jq -r '.tag_name // ""' <<<"$release") || die "cannot read release $id"
  [[ $tag_name == "$tag" ]] || die "release $id is published as ${tag_name:-no tag}, not $tag; stop and check GitHub Releases"
  ref=$(gh api "repos/$REPO/git/ref/tags/$tag") || die "release $tag is published, but its tag cannot be read"
  sha=$(jq -r 'if .object.type == "commit" then .object.sha else "" end' <<<"$ref") || die "cannot read the tag $tag"
  [[ $sha == "$commit" ]] || die "release $tag is published, but its tag points at ${sha:-no commit}, not the build commit $commit; stop and check GitHub"
  check_app_assets "$release" "$WORK/published/$tag"
  immutable=$(jq -r 'if has("immutable") then (.immutable | tostring) else "unknown" end' <<<"$release") ||
    die "cannot read release $id"
  if [[ $immutable == false ]]; then
    note "Warning: GitHub reports release $tag as not immutable. The catalog pins its deb's SHA256, so every app refuses a changed file; check Settings > General > Releases"
  fi
  if latest=$(gh api "repos/$REPO/releases/latest" 2>/dev/null) &&
    latest_tag=$(jq -r '.tag_name // ""' <<<"$latest" 2>/dev/null) && [[ $latest_tag == "$tag" ]]; then
    note "GitHub shows $tag as the latest release"
  else
    note "Warning: GitHub does not show $tag as the latest release. CK Dev 0.1.0 and 0.2.0 find updates only through it: open $(field draft_url) and choose \"Set as the latest release\""
  fi
}

print_publish_block() {
  local version id url sha
  version=$(field app_version)
  id=$(field draft_id)
  url=$(field draft_url)
  sha=$(field deb_sha256)
  cat <<BLOCK
DRAFT READY, NOT PUBLISHED: v$version (release $id)
  Draft:    $url
  SHA256:   $sha
  The build artifact, the draft's deb and its SHA256SUMS agree, and the deb's
  attestation verifies against $DESKTOP_WORKFLOW.

Your steps (this command never publishes, edits or deletes a release):
  1. Open the draft: $url
  2. Read the release notes; edit them there if needed.
  3. Keep "Set as the latest release" ticked (CK Dev 0.1.0 and 0.2.0 find
     the update through it).
  4. Click "Publish release".
This command waits (Ctrl+C pauses; the same command resumes) and checks the
draft again while it waits. Once it is published, it checks the release file
by file and adds CK Dev $version to the signed catalog.
BLOCK
}

# The release-mode up-front checks, all before any edit. A version commit is
# needed unless Cargo.toml already holds the version and MIN_SEQUENCE the
# served sequence (a resumed or restarted job).
desktop_release_preflight() {
  local head version current order notes served same sequence base_app min hold
  head=$(main_head)
  require_clean_checkout "$head"
  version=$TARGET_VERSION
  current=$(workspace_version)
  order=$(version_order "$version" "$current")
  [[ $order != lower ]] || die "v$version is lower than the version in Cargo.toml, $current"
  set_fields app_version "$version" app_tag "v$version" summary "app $version"
  build_ck
  notes="$NOTES_DIR/ck-dev-$version.txt"
  [[ -f $notes ]] || die "no release notes for CK Dev $version: write $notes ($NOTES_DIR/README.md), commit and push it, then run: $(job_command)"
  "$CK" notes check "$NOTES_DIR" >&2 || die "the release notes in $NOTES_DIR do not pass ck-release notes check"
  check_app_tag_unused
  check_publish_gate
  served="$WORK/served.json"
  fetch_served "$served"
  same=$(same_bytes "$served" catalog/catalog-v1.json)
  [[ $same == yes ]] || die "the published catalog differs from catalog/catalog-v1.json at $head; finish the job that uploaded it (./release.sh status), then run: $(job_command)"
  sequence=$(jq -r '.payload | @base64d | fromjson | .sequence | tostring' "$served") || die 'cannot read the published catalog'
  [[ $sequence =~ ^[1-9][0-9]*$ ]] || die 'the published catalog has no sequence'
  base_app=$(jq -r '.payload | @base64d | fromjson | .app.version // ""' "$served") || die 'cannot read the published catalog'
  if [[ -n $base_app ]]; then
    [[ $base_app =~ $APP_VERSION_RE ]] || die "the published catalog's app entry has no x.y.z version: $base_app"
    order=$(version_order "$version" "$base_app")
    [[ $order == higher ]] || die "the published catalog already offers CK Dev $base_app; an app release must be newer"
  fi
  min=$(min_sequence_of "$TRUST_RS")
  ((min <= sequence)) ||
    die "MIN_SEQUENCE in $TRUST_RS is $min, above the sequence GitHub serves ($sequence); an app built with it would refuse the published catalog. Stop and check $TRUST_RS"
  if [[ $current == "$version" && $min == "$sequence" ]]; then
    note "Cargo.toml is at $version and MIN_SEQUENCE at $sequence already; no version commit is needed"
    set_fields served_sequence "$sequence" build_commit "$head" phase bumped
    return 0
  fi
  hold=$(unpublished_jobs)
  [[ -z $hold ]] || die "$hold, and the version commit moves main so its candidate could no longer be published. Publish it first with its own command, then run: $(job_command)"
  set_fields served_sequence "$sequence" bump_base "$head" bump_from "$current" bump_min_from "$min" phase bumping
}

# --------------------------------------------------------------- catalog

signed_state() { # yes when the local envelope carries the prepared payload
  local tmp="$WORK/envelope-payload"
  if [[ ! -f catalog/catalog-v1.json ]]; then
    printf 'no\n'
    return 0
  fi
  # A half-written envelope is not signed yet.
  if ! jq -j '.payload | @base64d' catalog/catalog-v1.json >"$tmp" 2>/dev/null; then
    printf 'no\n'
    return 0
  fi
  same_bytes "$tmp" catalog/payload-v1.json
}

default_key_state() {
  if [[ ! -f $DEFAULT_KEY ]]; then
    printf 'absent\n'
  elif openssl pkey -in "$DEFAULT_KEY" -noout -passin pass: >/dev/null 2>&1; then
    printf 'usable\n'
  else
    printf 'locked\n'
  fi
}

check_signed_payload() {
  local sha want
  sha=$(sha256_of catalog/payload-v1.json)
  want=$(field payload_sha)
  [[ $sha == "$want" ]] || die 'catalog/payload-v1.json changed after it was signed; stop and check it'
}

print_sign_block() {
  local target
  target=$(field target_sequence)
  printf 'SIGN GATE: the catalog payload is ready (sequence %s). No key was touched.\n' "$target"
  printf 'Sign it in another terminal; this command waits, then uploads and checks it:\n\n'
  printf '  cd %q && \\\n' "$ROOT"
  cat <<'EOF'
  openssl pkey -in ~/.ck-dev-keys/ck-catalog-key-a.pem | \
    ./target/debug/ck-release sign --payload catalog/payload-v1.json --key - \
      --previous catalog/catalog-v1.json --out catalog/catalog-v1.json
EOF
}

# Ctrl+C pauses the wait; the same command resumes it.
wait_for_sign() {
  local signed deadline=''
  note 'waiting for the offline sign (Ctrl+C pauses; the same command resumes)'
  if [[ -n $SIGN_WAIT ]]; then
    deadline=$(($(date +%s) + SIGN_WAIT))
  fi
  while :; do
    sleep "$POLL_SECONDS"
    signed=$(signed_state)
    if [[ $signed == yes ]]; then
      return 0
    fi
    if [[ -n $deadline ]] && (($(date +%s) >= deadline)); then
      die "the catalog is not signed yet; sign it with the block above, then run the same command again: $(job_command)"
    fi
  done
}

report_done() {
  local target summary pushed tag version
  target=$(field target_sequence)
  summary=$(field summary)
  pushed=$(field catalog_push_commit)
  printf 'CATALOG CHECK GREEN.\nSequence %s (%s) is on main at %s; nothing is left to do.\n' "$target" "$summary" "$pushed"
  if [[ $KIND == withdraw && $TARGET_NAME == app ]]; then
    printf 'Apps stop offering CK Dev %s at their next catalog refresh. Its release, tag and attestation stay (D25), and installed copies keep running.\n' "$TARGET_VERSION"
  elif [[ $KIND == withdraw ]]; then
    tag=$(field tag)
    printf 'Apps stop offering %s at their next catalog refresh. Its release, tag and attestation stay (D25), and installed copies keep running.\n' "$tag"
  elif [[ $KIND == desktop ]]; then
    version=$(field app_version)
    printf 'CK Dev %s is published and in the signed catalog: CK Dev 0.3.0 and later offer it in the app. Older installs (0.1.0, 0.2.0) install it once by hand; its release notes give the command.\n' "$version"
  fi
}

# --------------------------------------------------------- commit and push

catalog_message() {
  local target summary
  target=$(field target_sequence)
  summary=$(field summary)
  printf 'chore(catalog): catalog sequence %s (%s)\n' "$target" "$summary"
}

# RELEASES.md, the list of every published release of the app and its
# runtimes, from GitHub's releases (drafts left out), the signed payload and
# every catalog committed on main. Rewritten in each catalog commit; the same
# inputs give the same bytes (no time stamp). The history is read without
# checking signatures, so an expired catalog still counts: it only says
# whether a tag was ever listed.
write_releases_md() {
  local commits c file entry out="$WORK/RELEASES.md" history="$WORK/history.jsonl" releases="$WORK/releases-list.json"
  local -a history_commits=()
  gh api --paginate "repos/$REPO/releases?per_page=100" >"$releases" || die 'cannot list the releases'
  commits=$(git log --full-history --format=%H -- catalog/catalog-v1.json) || die 'cannot read the history of catalog/catalog-v1.json'
  mapfile -t history_commits <<<"$commits"
  file="$WORK/historic.json"
  : >"$history" || die "cannot write $history"
  for c in "${history_commits[@]}"; do
    [[ $c =~ ^[0-9a-f]{40}$ ]] || continue
    if ! git show "$c:catalog/catalog-v1.json" >"$file" 2>/dev/null; then
      continue
    fi
    if ! entry=$(jq -c '.payload | @base64d | fromjson
      | {tags: [.runtimes[] | "\(.name)-\(.version)"], apps: [.app.version // empty]}' "$file" 2>/dev/null); then
      continue
    fi
    printf '%s\n' "$entry" >>"$history" || die "cannot write $history"
  done
  rm -f -- "$file"
  jq -rn --slurpfile releases "$releases" --slurpfile history "$history" \
    --slurpfile payload catalog/payload-v1.json --arg repo "$REPO" \
    --arg re2 "$(ck_release_version_re 2)" --arg re3 "$(ck_release_version_re 3)" \
    --arg re4 "$(ck_release_version_re 4)" '
    def parts: split(".") | map(tonumber);
    def cell: if . == "" then " " else " \(.) " end;
    def row: "|" + (map(cell) | join("|")) + "|";
    def link: "[\(.)](https://github.com/\($repo)/releases/tag/\(.))";
    $payload[0] as $p
    | ([$history[].tags[]] | unique) as $ever
    | ([$history[].apps[]] | unique) as $offered
    | [$p.runtimes[] | "\(.name)-\(.version)"] as $now
    | ($p.app.version // null) as $app
    | [$releases[][] | select((.draft | not) and ((.tag_name // "") != ""))
        | {tag: .tag_name, at: (.published_at // "")}] as $published
    | [ $published[] | select(.tag | test("\\Av(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\z"))
        | (.tag | ltrimstr("v")) as $v
        | . + {section: "app", version: $v,
            status: (if $v == $app then "offered in the app"
                     elif ($offered | index($v)) != null and ($app == null or ($v | parts) > ($app | parts))
                     then "withdrawn" else "" end)} ] as $apps
    | [ $published[]
        | (.tag | capture("\\A(?<name>php|nginx|mysql|valkey|mailpit|composer|phpmyadmin|adminer|node|postgresql)-(?<version>.+)\\z")) as $t
        | select($t.version | test("\\A" + ({mysql: $re4, postgresql: $re2}[$t.name] // $re3) + "\\z"))
        | .tag as $tag
        | . + {section: $t.name, version: $t.version,
            status: (if ($now | index($tag)) != null then "in the catalog"
                     elif ($ever | index($tag)) != null then "withdrawn"
                     else "not in the catalog" end)} ] as $runtimes
    | ($apps + $runtimes) as $rows
    | ["# Releases", "",
       "Every published release of CK Dev and its runtimes. `release.sh` rewrites this file in each catalog commit; do not edit it.",
       "", "Catalog sequence \($p.sequence)."]
      + ([["app", "CK Dev"], ["php", "PHP"], ["nginx", "Nginx"], ["mysql", "MySQL"], ["valkey", "Valkey"],
          ["mailpit", "Mailpit"], ["composer", "Composer"], ["phpmyadmin", "phpMyAdmin"],
          ["adminer", "Adminer"], ["node", "Node"], ["postgresql", "PostgreSQL"]]
         | map(.[0] as $s | .[1] as $title
             | [$rows[] | select(.section == $s)] | sort_by([.at, .tag]) | reverse
             | select(length > 0)
             | ["", "## \($title)", "", "| Version | Released | Status | Release |", "|---|---|---|---|"]
               + map([.version, .at[0:10], .status, (.tag | link)] | row))
         | add // [])
    | .[]' >"$out" || die 'cannot write RELEASES.md'
  cat -- "$out" >RELEASES.md || die 'cannot write RELEASES.md'
}

# RELEASES.md in the checkout: "clean", "modified", or "other" (untracked,
# deleted, added or unmerged), from git status.
releases_state() {
  local status line state=clean
  local -a lines=()
  status=$(git status --porcelain) || die 'cannot read the checkout status'
  [[ -n $status ]] || {
    printf 'clean\n'
    return 0
  }
  mapfile -t lines <<<"$status"
  for line in "${lines[@]}"; do
    case $line in
      ' M RELEASES.md' | 'M  RELEASES.md' | 'MM RELEASES.md')
        if [[ $state == clean ]]; then
          state=modified
        fi
        ;;
      *)
        if [[ ${line:3} == RELEASES.md || $line == *' -> RELEASES.md' ]]; then
          state=other
        fi
        ;;
    esac
  done
  printf '%s\n' "$state"
}

# The two files are the ones this job signed, and GitHub serves exactly that
# envelope, so the commit can only record what was checked.
check_catalog_served() {
  local served="$WORK/served.json" same
  check_signed_payload
  fetch_served "$served"
  same=$(same_bytes "$served" catalog/catalog-v1.json)
  [[ $same == yes ]] || die 'catalog/catalog-v1.json is not the catalog GitHub serves; nothing was committed. Stop and check both'
}

# The checkout's status as one word: "two" when it is exactly the two catalog
# files modified, "none" when neither catalog file is changed (other changes
# may remain), "other" for anything else. A modified RELEASES.md goes with
# the catalog commit, so it counts as neither.
catalog_status() {
  local status line catalog=0 other=0
  local -a lines=()
  status=$(git status --porcelain) || die 'cannot read the checkout status'
  if [[ -z $status ]]; then
    printf 'none\n'
    return 0
  fi
  mapfile -t lines <<<"$status"
  for line in "${lines[@]}"; do
    case $line in
      ' M catalog/payload-v1.json' | 'M  catalog/payload-v1.json' | 'MM catalog/payload-v1.json' | \
        ' M catalog/catalog-v1.json' | 'M  catalog/catalog-v1.json' | 'MM catalog/catalog-v1.json')
        catalog=$((catalog + 1))
        ;;
      # Deleted, renamed, added or unmerged.
      *catalog/payload-v1.json* | *catalog/catalog-v1.json*)
        catalog=$((catalog + 1))
        other=$((other + 1))
        ;;
      ' M RELEASES.md' | 'M  RELEASES.md' | 'MM RELEASES.md') ;;
      *) other=$((other + 1)) ;;
    esac
  done
  if ((catalog == 2 && other == 0)); then
    printf 'two\n'
  elif ((catalog == 0)); then
    printf 'none\n'
  else
    printf 'other\n'
  fi
}

# The runtime jobs a push would strand: the publish workflows run only at
# main's head, so a candidate not published yet could not be published after
# main moves. The app's build is not stranded: its draft is made at the
# commit it was dispatched at.
unpublished_jobs() {
  local file job kind phase list=''
  for file in "$JOBS_DIR"/*.json; do
    [[ -f $file ]] || continue
    job=$(jq -r '.job // ""' "$file") || die "cannot read $file"
    kind=$(jq -r '.kind // ""' "$file") || die "cannot read $file"
    phase=$(jq -r '.phase // ""' "$file") || die "cannot read $file"
    if [[ $job == "$JOB" || ! $kind =~ $RUNTIME_KIND_RE ]]; then
      continue
    fi
    case $phase in
      ready | build-dispatched | build-failed | candidate-ready | publish-dispatched | publish-failed)
        list+="${list:+; }job $job (phase $phase) is not published yet"
        ;;
    esac
  done
  printf '%s\n' "$list"
}

# Other jobs whose catalog is prepared but not on main yet: the version
# commit would move main away from the commit their catalog commit needs.
catalog_jobs_in_flight() {
  local file job phase list=''
  for file in "$JOBS_DIR"/*.json; do
    [[ -f $file ]] || continue
    job=$(jq -r '.job // ""' "$file") || die "cannot read $file"
    phase=$(jq -r '.phase // ""' "$file") || die "cannot read $file"
    [[ $job != "$JOB" ]] || continue
    case $phase in
      catalog-pinned | catalog-prepared | catalog-signed | catalog-uploaded | check-dispatched | check-failed | checked | committed)
        list+="${list:+; }job $job (phase $phase) has a catalog that is not on main yet"
        ;;
    esac
  done
  printf '%s\n' "$list"
}

# Stops before any commit, with the commands that do it by hand.
manual_commit() { # <reason>
  cat <<EOF
CATALOG CHECK GREEN, but the two catalog files and RELEASES.md were not
committed. This command commits and pushes them only from a checkout on main,
at the commit the catalog was prepared at, holding no other change, while no
other runtime job has a candidate waiting to be published.
To commit and push them yourself:

  git commit -m "$(catalog_message)" -- catalog/payload-v1.json catalog/catalog-v1.json RELEASES.md && \\
  git push origin HEAD:refs/heads/main

Then run $(job_command) again: it finds the catalog on main and finishes.
EOF
  die "$1"
}

# The test-mode build's summary; a release ends with report_done.
report_desktop() {
  local run commit version deb sha jobs
  run=$(field build_run_id)
  commit=$(field build_commit)
  version=$(field app_version)
  deb=$(field deb_file)
  sha=$(field deb_sha256)
  jobs=$(field build_jobs)
  cat <<EOF
DESKTOP BUILD GREEN (test mode: nothing was drafted or published).
  Run:      $run at $commit
  Jobs:     $jobs
  Artifact: $deb
  SHA256:   $sha
  Saved in: $WORK/artifact
To release the next version: ./release.sh desktop --release <x.y.z> (Cargo.toml is at $version)
EOF
}

# ------------------------------------------------------------------ steps
#
# Each step moves its job one phase on, or dies. Only the driver calls a
# step, and always as a plain statement.

step_preflight() {
  local head
  build_ck
  if [[ $CATALOG_ONLY != true ]]; then
    check_target
  fi
  head=$(main_head)
  require_clean_checkout "$head"
  if [[ $CATALOG_ONLY != true ]]; then
    version_ready "$KIND" "$(field runtime_version)" ||
      die "$KIND $(field runtime_version) cannot be released yet (see above); for a version that is not newer, set the next one (ck-release version next $KIND${LINE:+ $LINE}), commit it, then run: $(job_command)"
  fi
  case $KIND in
    re-sign) set_fields summary 're-sign' ;;
    withdraw) check_withdraw ;;
    restore) check_restore ;;
    *)
      check_tag_unused
      check_not_in_catalog
      check_publish_gate
      ;;
  esac
  wait_ci_green "$head"
  if [[ $CATALOG_ONLY == true ]]; then
    acquire_marker
    set_fields catalog_commit "$head" phase catalog-pinned
  else
    set_fields build_commit "$head" phase ready
  fi
}

step_dispatch_build() {
  local commit run head oses
  commit=$(field build_commit)
  adopt_run build "$BUILD_WORKFLOW" "$commit"
  run=$(field build_run_id)
  if [[ -z $run ]]; then
    head=$(main_head)
    [[ $head == "$commit" ]] || die "main moved from $commit to $head before the build was dispatched. Run: $(job_command) --restart"
    if [[ $KIND == php ]]; then
      oses=$(dispatch_oses)
      dispatch_run build "$BUILD_WORKFLOW" "$commit" -f clean=true -f lines="$LINE" -f oses="$oses"
    elif [[ $KIND == node ]]; then
      dispatch_run build "$BUILD_WORKFLOW" "$commit" -f name="$REPACK_NAME" -f line="$LINE"
    elif [[ -n $REPACK_NAME ]]; then
      dispatch_run build "$BUILD_WORKFLOW" "$commit" -f name="$REPACK_NAME"
    else
      dispatch_run build "$BUILD_WORKFLOW" "$commit"
    fi
    run=$(field build_run_id)
  fi
  set_fields phase build-dispatched
  note "$TITLE build run $run at $commit"
}

step_wait_build() {
  local run commit head look status conclusion tag
  run=$(field build_run_id)
  commit=$(field build_commit)
  head=$(main_head)
  if [[ $head != "$commit" ]]; then
    look=$(run_look "$run" "$TITLE build" "$commit")
    IFS=$'\t' read -r status conclusion <<<"$look"
    if [[ $status == completed && $conclusion != success ]]; then
      set_fields build_conclusion "$conclusion" phase build-failed
      return 0
    fi
    die "main moved from $commit to $head while $TITLE build run $run ran; its candidate can no longer be published. Run: $(job_command) --restart"
  fi
  conclusion=$(wait_run "$run" "$TITLE build" "$commit" "$BUILD_BUDGET")
  if [[ $conclusion != success ]]; then
    set_fields build_conclusion "$conclusion" phase build-failed
    return 0
  fi
  fetch_candidate "$run"
  set_fields phase candidate-ready
  tag=$(field tag)
  note "candidate ready: $tag from build run $run"
}

step_build_failed() {
  local run commit head conclusion
  run=$(field build_run_id)
  commit=$(field build_commit)
  conclusion=$(field build_conclusion)
  head=$(main_head)
  if [[ $head != "$commit" ]]; then
    archive_job "$TITLE build run $run ended with $conclusion and main has moved to $head; starting fresh"
    init_state
    return 0
  fi
  die "$TITLE build run $run ended with $conclusion at $commit. Push a fix (the job then starts fresh), or for a passing failure run: $(job_command) --retry"
}

step_dispatch_publish() {
  local commit run head build_run hashes
  commit=$(field build_commit)
  adopt_run publish "$PUBLISH_WORKFLOW" "$commit"
  run=$(field publish_run_id)
  if [[ -z $run ]]; then
    head=$(main_head)
    [[ $head == "$commit" ]] || die "main moved from $commit to $head; the publish workflow runs only at main's head, so this candidate cannot be published. Run: $(job_command) --restart"
    check_candidate_age
    check_publish_gate
    build_run=$(field build_run_id)
    hashes=$(field candidate_hashes)
    note "publishing build run $build_run at $commit; candidate hashes:"
    note "$hashes"
    if [[ $KIND == node ]]; then
      dispatch_run publish "$PUBLISH_WORKFLOW" "$commit" -f name="$REPACK_NAME" -f line="$LINE" -f run_id="$build_run" -f commit="$commit"
    elif [[ -n $REPACK_NAME ]]; then
      dispatch_run publish "$PUBLISH_WORKFLOW" "$commit" -f name="$REPACK_NAME" -f run_id="$build_run" -f commit="$commit"
    else
      dispatch_run publish "$PUBLISH_WORKFLOW" "$commit" -f run_id="$build_run" -f commit="$commit"
    fi
    run=$(field publish_run_id)
  fi
  set_fields phase publish-dispatched
  note "$TITLE publish run $run (D27: no approval click)"
}

step_wait_publish() {
  local run commit conclusion verdict tag
  run=$(field publish_run_id)
  commit=$(field build_commit)
  tag=$(field tag)
  conclusion=$(wait_run "$run" "$TITLE publish" "$commit" "$WAIT_PUBLISH")
  if [[ $conclusion != success ]]; then
    set_fields publish_conclusion "$conclusion" phase publish-failed
    return 0
  fi
  verdict=$(release_verdict)
  [[ $verdict == published ]] || die "publish run $run succeeded, but GitHub does not show $tag as published ($verdict)"
  set_fields phase published
  note "published: $tag at $commit"
}

step_publish_failed() {
  local run commit head conclusion verdict tag
  run=$(field publish_run_id)
  commit=$(field build_commit)
  conclusion=$(field publish_conclusion)
  tag=$(field tag)
  verdict=$(release_verdict)
  case $verdict in
    published)
      note "publish run $run ended with $conclusion, but $tag is published and matches the candidate; going on"
      set_fields phase published
      return 0
      ;;
    draft*)
      die "publish run $run ended with $conclusion and left a draft (release ${verdict#draft }). Delete it by hand in GitHub Releases while it still says Draft, then run: $(job_command) --retry"
      ;;
  esac
  head=$(main_head)
  [[ $head == "$commit" ]] || die "publish run $run ended with $conclusion and nothing was published, but main moved from $commit to $head. Run: $(job_command) --restart"
  check_candidate_age
  die "publish run $run ended with $conclusion; nothing was published. To publish the same candidate again (no rebuild), run: $(job_command) --retry"
}

# Once published, a moved main no longer strands the release: the catalog
# phase pins itself to a clean checkout at main's current head.
step_catalog_pin() {
  local head tag hashes line file found want
  local -a lines=() built=()
  head=$(main_head)
  require_clean_checkout "$head"
  if [[ $KIND == desktop ]]; then
    acquire_marker
    set_fields catalog_commit "$head" phase catalog-pinned
    note "the catalog phase is pinned to $head"
    return 0
  fi
  # The switch is read again, at the checkout the catalog is signed from: the
  # catalog prepare holds the new release to it, so a switch edited since the
  # build (in this run or between runs) would stop the job there holding the
  # marker, and block every other catalog operation.
  PLATFORMS=$(runtime_platforms "$KIND")
  tag=$(field tag)
  hashes=$(field candidate_hashes)
  mapfile -t lines <<<"$hashes"
  for line in "${lines[@]}"; do
    file=${line##* }
    file=${file#"$tag"-}
    built+=("${file%.tar.gz}")
  done
  found=$(printf '%s\n' "${built[@]}" | LC_ALL=C sort) || die 'cannot sort the candidate platforms'
  want=$(LC_ALL=C sort <<<"$PLATFORMS") || die 'cannot sort the active platforms'
  [[ $found == "$want" ]] ||
    die "the platform switch changed after this build: $tag holds ${found//$'\n'/, }, and catalog/platforms.json now asks for ${want//$'\n'/, }; put catalog/platforms.json back, then run: $(job_command) (--restart is refused once a release is published)"
  # Checked again before the marker: the catalog may have changed since the
  # up-front checks, and a refusal here holds nothing.
  version_ready "$KIND" "$(field runtime_version)" ||
    die "$tag is published, but the catalog cannot take it yet (see above). The job keeps it and holds no catalog marker, so the app release can go first; then run: $(job_command)"
  acquire_marker
  set_fields catalog_commit "$head" phase catalog-pinned
  note "the catalog phase is pinned to $head"
}

# The payload is built and checked outside the checkout, and moved into
# catalog/payload-v1.json only once every check passed. By default it is
# built on the served catalog (ck-release payload build --base): every entry
# the job does not change is carried as signed, and only the job's own
# release is downloaded and measured. A re-sign, and a job given --full,
# measure every release again.
step_catalog_prepare() {
  local head served base_payload list base target tag t expiry sorted expected new_tag sha baseline summary same last rules
  local listed rebuilt base_app app app_mode order deb_sha full fetch_tag
  local -a current=() tags=() build_args=() verify_args=()
  head=$(main_head)
  require_clean_checkout "$head"
  if [[ $CATALOG_ONLY != true && $KIND != desktop ]]; then
    PLATFORMS=$(runtime_platforms "$KIND")
  fi
  # --full given now counts as well as the one stored before.
  full=$(field full)
  if [[ $FULL == true ]]; then
    full=true
    set_fields full true
  fi
  if [[ $KIND == re-sign ]]; then
    full=true
  elif [[ $full != true ]]; then
    full=false
  fi
  build_ck
  served="$WORK/served.json"
  fetch_served "$served"
  same=$(same_bytes "$served" catalog/catalog-v1.json)
  [[ $same == yes ]] || die "the published catalog differs from catalog/catalog-v1.json at $head; the new catalog is signed on top of the published one, so update main first"
  base_payload="$WORK/base-payload.json"
  jq -j '.payload | @base64d' "$served" >"$base_payload" || die 'cannot read the payload inside the published catalog'
  base=$(jq -r '.sequence // 0 | tostring' "$base_payload") || die 'cannot read the published catalog'
  [[ $base =~ ^[1-9][0-9]*$ ]] || die 'the published catalog has no sequence'
  target=$((base + 1))
  list=$(jq -r '.runtimes[] | "\(.name)-\(.version)"' "$base_payload") || die 'cannot read the published catalog'
  [[ -n $list ]] || die 'the published catalog lists no runtimes'
  mapfile -t current <<<"$list"
  tags=("${current[@]}")
  new_tag=''
  fetch_tag=''
  tag=$(field tag)
  base_app=$(jq -r '.app.version // ""' "$base_payload") || die 'cannot read the published catalog'
  case $KIND in
    re-sign | desktop) ;;
    withdraw)
      if [[ $TARGET_NAME == app ]]; then
        # The runtime set stays as it is.
        [[ $base_app == "$TARGET_VERSION" ]] ||
          die "CK Dev $TARGET_VERSION is not the app entry of the published catalog (it offers ${base_app:-none}); there is nothing to withdraw"
      else
        # --last given now counts as well as the one stored at the up-front
        # checks: the set can shrink in between.
        last=$(field last)
        if [[ $LAST == true ]]; then
          last=true
          set_fields last true
        fi
        check_withdraw_set "$tag" "$last" "$base_payload"
        tags=()
        for t in "${current[@]}"; do
          if [[ $t != "$tag" ]]; then
            tags+=("$t")
          fi
        done
        ((${#tags[@]} > 0)) || die "withdrawing $tag would leave the catalog empty"
      fi
      ;;
    *)
      for t in "${current[@]}"; do
        [[ $t != "$tag" ]] || die "$tag is already in the published catalog"
      done
      tags+=("$tag")
      fetch_tag=$tag
      # A restored version keeps whatever notes file it has; a new release
      # must carry one.
      if [[ $KIND != restore ]]; then
        new_tag=$tag
      fi
      ;;
  esac
  # The app entry: the desktop job's new release, left out by withdraw app,
  # and kept as published by every other job.
  app=$base_app
  app_mode=kept
  if [[ $KIND == desktop ]]; then
    app=$(field app_version)
    app_mode=new
    if [[ -n $base_app ]]; then
      order=$(version_order "$app" "$base_app")
      [[ $order == higher ]] || die "the published catalog already offers CK Dev $base_app; an app release must be newer"
    fi
  elif [[ $KIND == withdraw && $TARGET_NAME == app ]]; then
    app=''
    app_mode=none
  elif [[ -z $base_app ]]; then
    app_mode=none
  fi
  expiry=$(expiry_90_days)
  build_args=(--expires "$expiry" --notes "$NOTES_DIR" --out "$WORK/payload.json")
  verify_args=(--payload "$WORK/payload.json")
  if [[ $full == true ]]; then
    fetch_releases "$new_tag" "${tags[@]}"
    build_args+=(--releases "$WORK/releases" --sequence "$target")
    verify_args+=(--releases "$WORK/releases")
    if [[ -n $app ]]; then
      fetch_app "$app"
      build_args+=(--app "$WORK/app/v$app")
      verify_args+=(--app "$WORK/app/v$app")
    fi
  else
    build_args+=(--base "$served")
    verify_args+=(--base "$served")
    if [[ -n $fetch_tag ]]; then
      fetch_releases "$new_tag" "$fetch_tag"
      build_args+=(--releases "$WORK/releases")
      verify_args+=(--releases "$WORK/releases")
    fi
    if [[ $KIND == withdraw && $TARGET_NAME == app ]]; then
      build_args+=(--drop-app)
    elif [[ $KIND == withdraw ]]; then
      build_args+=(--drop "$tag")
    fi
    if [[ $app_mode == new ]]; then
      fetch_app "$app"
      build_args+=(--app "$WORK/app/v$app")
      verify_args+=(--app "$WORK/app/v$app")
    fi
  fi
  if [[ $full == true ]]; then
    "$CK" payload build "${build_args[@]}" >&2 || die 'ck-release payload build failed'
  else
    "$CK" payload build "${build_args[@]}" >&2 ||
      die "ck-release payload build failed; if the served catalog has expired, run: $(job_command) --full"
  fi
  rules=$(platform_rules "${tags[@]}")
  sorted=$(printf '%s\n' "${tags[@]}" | LC_ALL=C sort) || die 'cannot sort the runtime set'
  expected=${sorted//$'\n'/,}
  jq -e --argjson target "$target" --arg expected "$expected" --arg new "$new_tag" --argjson rules "$rules" '
    .sequence == $target and
    (([.runtimes[] | "\(.name)-\(.version)"] | sort | join(",")) == $expected) and
    all(.runtimes[];
      [.artifacts[] | "\(.os)/\(.arch)"] as $have
      | $rules.known[.name] as $known
      | $known != null
        and ($have | length) > 0
        and ($have | length) == ($have | unique | length)
        and (if "\(.name)-\(.version)" == $new
             then ($have | sort) == ($rules.active | sort)
             else ($have - $known | length == 0) end)) and
    all(.runtimes[].artifacts[];
      (.url | startswith("https://github.com/ckm-php/ckm-dev/releases/download/"))) and
    ($new == "" or any(.runtimes[]; "\(.name)-\(.version)" == $new and ((.notes // "") | length > 0)))
  ' "$WORK/payload.json" >/dev/null || die "the payload is not sequence $target over exactly $expected, the new release with exactly the active platforms and every other with one or more known ones, and the new release's notes"
  # Every entry the job keeps must be the published one. Carried on the
  # served catalog, it is that entry exactly, notes included; measured
  # again (--full, re-sign), only its notes are free to change. So a kept
  # release keeps the archives it was published with (D37).
  jq -e --slurpfile base "$base_payload" --argjson full "$full" '
    def key: "\(.name)-\(.version)";
    def core: if $full then {name, version, license, artifacts} else . end;
    ([$base[0].runtimes[] | {key: key, value: core}] | from_entries) as $old
    | all(.runtimes[]; $old[key] == null or $old[key] == core)
  ' "$WORK/payload.json" >/dev/null ||
    die 'a kept runtime differs from the published catalog in its name, version, licence or artifacts (or, carried, its notes); stop and check its release'
  # The same rule for the app entry: kept as published, new only in the
  # desktop job, gone only after withdraw app.
  case $app_mode in
    new)
      deb_sha=$(field deb_sha256)
      jq -e --arg version "$app" --arg sha "$deb_sha" \
        --arg url "https://github.com/$REPO/releases/download/v$app/ck-dev_${app}_amd64.deb" '
        .app.version == $version and ((.app.notes // "") | length > 0) and (.app.artifacts | length == 1)
        and (.app.artifacts[0] | .os == "linux" and .arch == "x86_64" and .kind == "deb"
          and .url == $url and .sha256 == $sha)
      ' "$WORK/payload.json" >/dev/null ||
        die "the payload's app entry is not CK Dev $app with its notes and exactly the checked deb of release v$app"
      ;;
    kept)
      jq -e --slurpfile base "$base_payload" --argjson full "$full" '
        def core: if $full then {version, artifacts} else . end;
        (.app | core) == ($base[0].app | core)' "$WORK/payload.json" >/dev/null ||
        die "the app entry differs from the published catalog in its version or package (or, carried, its notes); stop and check release v$app"
      ;;
    none)
      jq -e 'has("app") | not' "$WORK/payload.json" >/dev/null || die 'the payload carries an app entry this job does not sign'
      ;;
  esac
  "$CK" assets verify "${verify_args[@]}" >&2 || die 'ck-release assets verify failed'
  if [[ $KIND == restore ]]; then
    listed=$(signed_listing "$tag")
    [[ -n $listed ]] ||
      die "$tag was never listed by a signed catalog committed on main that still verifies; run $(job_command) --restart to start over"
    rebuilt=$(jq -c --arg tag "$tag" '[.runtimes[] | select("\(.name)-\(.version)" == $tag)][0].artifacts
      | map({url, sha256, size}) | sort_by(.url)' "$WORK/payload.json") || die 'cannot read the new payload'
    [[ $rebuilt == "$listed" ]] ||
      die "the rebuilt $tag differs from the entry a signed catalog listed (the url, sha256 or size of an archive, or an archive more or less); stop and check its release, then run $(job_command) --restart to start over"
  fi
  sha=$(sha256_of "$WORK/payload.json")
  baseline=$(sha256_of "$served")
  mv -- "$WORK/payload.json" catalog/payload-v1.json || die 'cannot write catalog/payload-v1.json'
  set_fields payload_sha "$sha" baseline_sha "$baseline" base_sequence "$base" \
    target_sequence "$target" expiry "$expiry" catalog_commit "$head" phase catalog-prepared
  summary=$(field summary)
  note "catalog payload ready: sequence $target, expires $expiry ($summary)"
}

step_sign() {
  local sha want signed key_state
  sha=$(sha256_of catalog/payload-v1.json)
  want=$(field payload_sha)
  if [[ $sha != "$want" ]]; then
    set_fields phase catalog-pinned
    die "catalog/payload-v1.json changed after it was prepared; discard the change (git checkout -- catalog/payload-v1.json), then run the same command to prepare it again: $(job_command)"
  fi
  signed=$(signed_state)
  if [[ $signed != yes ]]; then
    key_state=$(default_key_state)
    if [[ $key_state == usable ]]; then
      build_ck
      note "signing with the default key A (D28): $DEFAULT_KEY"
      "$CK" sign --payload catalog/payload-v1.json --previous catalog/catalog-v1.json \
        --out catalog/catalog-v1.json >&2 || die 'ck-release sign failed; nothing was uploaded'
    else
      print_sign_block
      wait_for_sign
    fi
  fi
  build_ck
  "$CK" verify catalog/catalog-v1.json --payload catalog/payload-v1.json >&2 ||
    die 'catalog/catalog-v1.json does not verify, or does not carry the prepared payload'
  set_fields phase catalog-signed
}

# `--clobber` deletes the served asset before it uploads (and replaces a
# leftover "starter" one), so a failed upload can leave the release without a
# catalog. The baseline is recorded as upload_started first: a missing asset
# after this job's own upload over that baseline is uploaded again; any other
# missing asset stops the job.
upload_catalog() {
  local served="$WORK/served.json" same tries=0
  note 'uploading the signed catalog'
  gh release upload "$CATALOG_TAG" catalog/catalog-v1.json -R "$REPO" --clobber >&2 ||
    die "the upload failed; run the same command again to retry it: $(job_command)"
  while :; do
    fetch_served "$served"
    same=$(same_bytes "$served" catalog/catalog-v1.json)
    if [[ $same == yes ]]; then
      break
    fi
    tries=$((tries + 1))
    ((tries < FIND_TRIES)) || die "GitHub does not serve the uploaded catalog yet; run the same command again: $(job_command)"
    sleep "$POLL_SECONDS"
  done
}

# A failed upload leaves the job here, so the same command retries it.
step_upload() {
  local served asset started same sha baseline committed
  check_signed_payload
  build_ck
  "$CK" verify catalog/catalog-v1.json --payload catalog/payload-v1.json >&2 ||
    die 'catalog/catalog-v1.json does not verify, or does not carry the prepared payload'
  baseline=$(field baseline_sha)
  asset=$(catalog_asset)
  if [[ $asset == absent ]]; then
    started=$(field upload_started)
    [[ -n $started && $started == "$baseline" ]] ||
      die "the release $CATALOG_TAG holds no uploaded catalog-v1.json, and this job did not start an upload over the catalog it signed on; the app cannot fetch a catalog until one is served. Stop and check the release's assets on GitHub before going on"
    # A newer catalog committed meanwhile may be the one that went missing.
    committed="$WORK/committed.json"
    git show HEAD:catalog/catalog-v1.json >"$committed" || die 'cannot read the committed catalog/catalog-v1.json'
    sha=$(sha256_of "$committed")
    [[ $sha == "$baseline" ]] ||
      die "the release $CATALOG_TAG holds no uploaded catalog-v1.json, and the committed catalog/catalog-v1.json is no longer the one this job signed on; another catalog may have been uploaded and lost since. Stop and check the release's assets and main's history on GitHub before going on"
    note "the release $CATALOG_TAG lost its catalog in this job's failed upload"
    upload_catalog
  else
    served="$WORK/served.json"
    fetch_served "$served"
    same=$(same_bytes "$served" catalog/catalog-v1.json)
    if [[ $same != yes ]]; then
      sha=$(sha256_of "$served")
      [[ $sha == "$baseline" ]] || die 'the published catalog is neither the one this job signed on nor its own; stop and check GitHub before going on'
      set_fields upload_started "$baseline"
      upload_catalog
    fi
  fi
  # The served catalog is this job's now: the next job builds on top of it
  # once the two files are committed.
  release_marker
  set_fields phase catalog-uploaded
  note 'the signed catalog is published'
}

step_dispatch_check() {
  local run
  adopt_run check "$CHECK_WORKFLOW" ''
  run=$(field check_run_id)
  if [[ -z $run ]]; then
    dispatch_run check "$CHECK_WORKFLOW" '' -f mode=run
    run=$(field check_run_id)
  fi
  set_fields phase check-dispatched
  note "Catalog check run $run"
}

step_wait_check() {
  local run commit conclusion
  run=$(field check_run_id)
  commit=$(field check_commit)
  conclusion=$(wait_run "$run" 'Catalog check' "$commit" "$WAIT_CHECK")
  if [[ $conclusion != success ]]; then
    set_fields check_conclusion "$conclusion" phase check-failed
    return 0
  fi
  set_fields phase checked
}

step_check_failed() {
  local run conclusion
  run=$(field check_run_id)
  conclusion=$(field check_conclusion)
  die "Catalog check run $run ended with $conclusion. For a passing failure run: $(job_command) --retry. A real fault in the published catalog is fixed by a new sequence: commit these two catalog files, fix the cause, then run ./release.sh re-sign"
}

# One commit of exactly the two catalog files and the rewritten RELEASES.md,
# on top of the commit the catalog was prepared at. A clean checkout already
# one commit ahead is a commit made before the last command stopped (or by
# hand), and is taken as it is: nothing is ever committed twice.
step_commit() {
  local commit verdict local_head head parent names branch problem hold message new releases what
  local -a files=()
  commit=$(field catalog_commit)
  check_catalog_served
  verdict=$(catalog_status)
  local_head=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  if [[ $verdict == none ]]; then
    head=$(main_head)
    if [[ $head == "$local_head" ]]; then
      note "main already holds the signed catalog at $head"
      set_fields catalog_push_commit "$head" phase 'done'
      return 0
    fi
    parent=$(git rev-parse HEAD~1 2>/dev/null) || parent=''
    names=$(git diff --no-renames --name-only HEAD~1 HEAD 2>/dev/null | LC_ALL=C sort) || names=''
    [[ $parent == "$commit" && ($names == $'catalog/catalog-v1.json\ncatalog/payload-v1.json' ||
      $names == $'RELEASES.md\ncatalog/catalog-v1.json\ncatalog/payload-v1.json') ]] ||
      die "the checkout holds the signed catalog at $local_head, which is not one commit of only the two catalog files (and RELEASES.md) on top of $commit, and main is at $head; push it to main yourself, then run: $(job_command)"
    note "found the catalog commit $local_head"
    set_fields catalog_push_commit "$local_head" phase committed
    return 0
  fi
  write_releases_md
  releases=$(releases_state)
  [[ $releases != other ]] ||
    manual_commit "RELEASES.md is not a tracked, modified file of this checkout (add it with git add RELEASES.md first):
$(git status --porcelain)"
  branch=$(git symbolic-ref -q --short HEAD) || branch=''
  [[ $branch == main ]] || manual_commit "the checkout is on ${branch:-no branch}, not main"
  problem=$(origin_problem)
  [[ -z $problem ]] || manual_commit "$problem"
  [[ $local_head == "$commit" ]] || manual_commit "the checkout is at $local_head, not $commit, where the catalog was prepared"
  head=$(main_head)
  [[ $head == "$commit" ]] || manual_commit "main moved from $commit to $head since the catalog was prepared"
  if [[ $verdict != two ]]; then
    manual_commit "the checkout holds other changes than the two catalog files and RELEASES.md:
$(git status --porcelain)"
  fi
  hold=$(unpublished_jobs)
  [[ -z $hold ]] || manual_commit "$hold, and pushing moves main so its candidate could no longer be published. Publish it first with its own command (it stops before its catalog step while these files are not committed), then run $(job_command) again"
  message=$(catalog_message)
  files=(catalog/payload-v1.json catalog/catalog-v1.json)
  what='the two catalog files'
  if [[ $releases == modified ]]; then
    files+=(RELEASES.md)
    what='the two catalog files and RELEASES.md'
  fi
  note "committing $what: $message"
  git commit --only -m "$message" -- "${files[@]}" >&2 ||
    die "git commit failed, so nothing was committed or pushed; fix the cause, then run: $(job_command)"
  new=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  [[ $new =~ ^[0-9a-f]{40}$ && $new != "$commit" ]] || die "git commit made no new commit; the checkout is at ${new:-nothing}"
  verdict=$(catalog_status)
  releases=$(releases_state)
  [[ $verdict == none && $releases == clean ]] ||
    die "after the commit $new the catalog files or RELEASES.md still differ from it; stop and check the checkout"
  set_fields catalog_push_commit "$new" phase committed
}

# A fast-forward of main to the catalog commit.
step_push() {
  local commit new local_head head verdict
  commit=$(field catalog_commit)
  new=$(field catalog_push_commit)
  check_catalog_served
  verdict=$(catalog_status)
  local_head=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  head=$(main_head)
  if [[ $head == "$local_head" && $verdict == none ]]; then
    # Pushed before the last command stopped, or by hand after a rebase.
    set_fields catalog_push_commit "$head" phase 'done'
    return 0
  fi
  [[ $local_head == "$new" ]] ||
    die "the checkout is at $local_head, not the catalog commit $new; push the catalog to main yourself, then run: $(job_command)"
  [[ $head == "$commit" ]] ||
    die "main moved from $commit to $head after the catalog commit $new was made, so it is not pushed. Put it on top by hand (git pull --rebase, then git push origin HEAD:refs/heads/main), then run: $(job_command)"
  push_to_main "$new"
  set_fields phase 'done'
}

# Why origin is not exactly $REPO on GitHub, for fetching and for every
# push address (a pushurl may point elsewhere); empty when it is.
origin_problem() {
  local origin pushes
  local -a urls=()
  origin=$(git remote get-url origin) || origin=''
  if [[ ! $origin =~ $ORIGIN_RE ]]; then
    printf "the checkout's origin is %s, not %s on GitHub" "${origin:-not set}" "$REPO"
    return 0
  fi
  pushes=$(git remote get-url --push --all origin) || pushes=''
  mapfile -t urls <<<"$pushes"
  if ((${#urls[@]} != 1)) || [[ ! ${urls[0]} =~ $ORIGIN_RE ]]; then
    printf "the checkout's origin pushes to %s, not only %s on GitHub" "${pushes:-nothing}" "$REPO"
  fi
}

# A fast-forward push of <commit> to main, never forced; it returns once
# GitHub shows main there.
push_to_main() { # <commit>
  local new=$1 problem head tries=0
  problem=$(origin_problem)
  [[ -z $problem ]] ||
    die "$problem, so $new is not pushed; push it to main yourself, then run: $(job_command)"
  note "pushing $new to main"
  git push origin "$new:refs/heads/main" >&2 ||
    die "the push of $new to main was refused (nothing is ever forced); run the same command again to retry: $(job_command)"
  while :; do
    head=$(main_head)
    if [[ $head == "$new" ]]; then
      break
    fi
    tries=$((tries + 1))
    ((tries < FIND_TRIES)) || die "pushed $new, but GitHub shows main at $head; run the same command again: $(job_command)"
    sleep "$POLL_SECONDS"
  done
}

# The app's build. In test mode it never reads a runtime job's state and
# never takes the catalog marker, so the two never block each other. A
# release takes the marker only for its catalog phases.
step_desktop_preflight() {
  local head version
  if [[ $RELEASE == true ]]; then
    desktop_release_preflight
    return 0
  fi
  head=$(main_head)
  require_clean_checkout "$head"
  version=$(workspace_version)
  set_fields app_version "$version" app_tag "v$version"
  wait_ci_green "$head"
  set_fields build_commit "$head" phase ready
}

# One commit of exactly the version edits on top of the commit the checks
# ran at. A clean checkout already one commit ahead holding the version is a
# commit made before the last command stopped, and is taken as it is.
step_desktop_bump() {
  local base version from min_from sequence head local_head parent names line branch problem hold members message new status
  local now_version now_min
  base=$(field bump_base)
  version=$(field app_version)
  from=$(field bump_from)
  min_from=$(field bump_min_from)
  sequence=$(field served_sequence)
  local_head=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  if [[ $local_head != "$base" ]]; then
    parent=$(git rev-parse HEAD~1 2>/dev/null) || parent=''
    names=$(git diff --no-renames --name-only HEAD~1 HEAD 2>/dev/null | LC_ALL=C sort) || names=''
    status=$(git status --porcelain) || die 'cannot read the checkout status'
    [[ $parent == "$base" && -z $status && -n $names ]] ||
      die "the checkout is at $local_head, neither $base, where the version commit is made, nor one clean commit on top of it. Put the checkout back at $base, then run: $(job_command)"
    while IFS= read -r line; do
      [[ $line == Cargo.toml || $line == Cargo.lock || $line == "$TRUST_RS" ]] ||
        die "the commit $local_head on top of $base changes $line, which is not a version file; push it yourself if it is right, then run: $(job_command) --restart"
    done <<<"$names"
    now_version=$(workspace_version)
    now_min=$(min_sequence_of "$TRUST_RS")
    [[ $now_version == "$version" && $now_min == "$sequence" ]] ||
      die "the commit $local_head on top of $base does not set version $version and MIN_SEQUENCE $sequence; put the checkout back at $base, then run: $(job_command)"
    note "found the version commit $local_head"
    set_fields bump_commit "$local_head" phase bump-committed
    return 0
  fi
  head=$(main_head)
  [[ $head == "$base" ]] || die "main moved from $base to $head before the version commit; run: $(job_command) --restart"
  branch=$(git symbolic-ref -q --short HEAD) || branch=''
  [[ $branch == main ]] || die "the checkout is on ${branch:-no branch}, not main; nothing was committed"
  problem=$(origin_problem)
  [[ -z $problem ]] || die "$problem; nothing was committed"
  check_bump_status
  hold=$(unpublished_jobs)
  [[ -z $hold ]] || die "$hold, and the version commit moves main so its candidate could no longer be published. Publish it first with its own command, then run: $(job_command)"
  hold=$(catalog_jobs_in_flight)
  [[ -z $hold ]] || die "$hold, and the version commit would move main under it. Finish it first with its own command, then run: $(job_command)"
  members=$(member_count Cargo.toml)
  ((members > 0)) || die 'Cargo.toml lists no workspace members'
  if [[ $from == "$version" ]]; then
    bump_file 1 Cargo.toml 0 toml_with_version "$version"
    bump_file 2 Cargo.lock 0 lock_with_version "$from" "$version"
  else
    bump_file 1 Cargo.toml 1 toml_with_version "$version"
    bump_file 2 Cargo.lock "$members" lock_with_version "$from" "$version"
  fi
  if [[ $min_from == "$sequence" ]]; then
    bump_file 3 "$TRUST_RS" 0 trust_with_min "$sequence"
  else
    bump_file 3 "$TRUST_RS" 1 trust_with_min "$sequence"
  fi
  write_bumps
  check_bump_status
  message="App version $version"
  note "committing the version files: $message"
  git commit --only -m "$message" -- Cargo.toml Cargo.lock "$TRUST_RS" >&2 ||
    die "git commit failed, so nothing was committed or pushed; fix the cause, then run: $(job_command)"
  new=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  [[ $new =~ ^[0-9a-f]{40}$ && $new != "$base" ]] || die "git commit made no new commit; the checkout is at ${new:-nothing}"
  status=$(git status --porcelain) || die 'cannot read the checkout status'
  [[ -z $status ]] || die "after the version commit $new the checkout still holds changes; stop and check it:
$status"
  set_fields bump_commit "$new" phase bump-committed
}

step_desktop_push_bump() {
  local base new local_head head
  base=$(field bump_base)
  new=$(field bump_commit)
  local_head=$(git rev-parse HEAD) || die 'cannot read the checkout head'
  head=$(main_head)
  if [[ $head != "$new" ]]; then
    [[ $local_head == "$new" ]] ||
      die "the checkout is at $local_head, not the version commit $new; push it to main yourself, then run: $(job_command)"
    [[ $head == "$base" ]] ||
      die "main moved from $base to $head after the version commit $new was made, so it is not pushed. Put it on top by hand (git pull --rebase, then git push origin HEAD:refs/heads/main), then run: $(job_command) --restart"
    push_to_main "$new"
  fi
  set_fields build_commit "$new" phase bumped
}

# The build runs at main's head, and that head's CI must be green.
step_desktop_ci() {
  local commit head
  commit=$(field build_commit)
  head=$(main_head)
  [[ $head == "$commit" ]] ||
    die "main moved from $commit to $head before the app build was dispatched; run: $(job_command) --restart (it keeps the version commit)"
  wait_ci_green "$commit"
  set_fields phase ready
}

step_desktop_dispatch() {
  local commit run head
  commit=$(field build_commit)
  adopt_run build "$DESKTOP_WORKFLOW" "$commit"
  run=$(field build_run_id)
  if [[ -z $run ]]; then
    head=$(main_head)
    [[ $head == "$commit" ]] || die "main moved from $commit to $head before the desktop build was dispatched. Run: $(job_command) --restart"
    dispatch_run build "$DESKTOP_WORKFLOW" "$commit" -f release="$RELEASE"
    run=$(field build_run_id)
  fi
  set_fields phase build-dispatched
  note "Desktop build run $run at $commit (release=$RELEASE)"
}

# The run must have built and install-tested the deb, and drafted it exactly
# when asked to. A run that succeeded with any other set of jobs is refused:
# nothing is taken from it.
step_desktop_wait() {
  local run commit conclusion jobs attempt deb install draft summary want_draft
  run=$(field build_run_id)
  commit=$(field build_commit)
  conclusion=$(wait_run "$run" 'Desktop build' "$commit" "$WAIT_DESKTOP")
  jobs=$(desktop_jobs "$run")
  IFS=$'\t' read -r attempt deb install draft <<<"$jobs"
  summary="$JOB_DEB: $deb; $JOB_INSTALL: $install; $JOB_DRAFT: $draft"
  if [[ $conclusion != success ]]; then
    set_fields build_conclusion "$conclusion" build_jobs "$summary" phase build-failed
    return 0
  fi
  want_draft=skipped
  if [[ $RELEASE == true ]]; then
    want_draft=success
  fi
  [[ $deb == success && $install == success && $draft == "$want_draft" ]] ||
    die "Desktop build run $run succeeded, but its jobs are not what this job needs ($summary): the deb and the install test must succeed, and the draft job must be $want_draft. Nothing is taken from it; check the workflow, then run: $(job_command) --restart"
  [[ $attempt =~ ^[1-9][0-9]*$ ]] || die "Desktop build run $run reports no run attempt"
  fetch_deb "$run"
  if [[ $RELEASE == true ]]; then
    set_fields build_attempt "$attempt" build_jobs "$summary" phase built
  else
    set_fields build_attempt "$attempt" build_jobs "$summary" phase 'done'
  fi
}

step_desktop_failed() {
  local run commit conclusion jobs head hint=''
  run=$(field build_run_id)
  commit=$(field build_commit)
  conclusion=$(field build_conclusion)
  jobs=$(field build_jobs)
  head=$(main_head)
  if [[ $head != "$commit" ]]; then
    archive_job "Desktop build run $run ended with $conclusion and main has moved to $head; starting fresh"
    init_state
    return 0
  fi
  if [[ $RELEASE == true ]]; then
    hint=' A failed draft job can leave a draft behind: delete it by hand in GitHub Releases while it still says Draft; --retry checks for one first.'
  fi
  die "Desktop build run $run ended with $conclusion at $commit ($jobs). Push a fix (the job then starts fresh), or for a passing failure run: $(job_command) --retry.$hint"
}

step_desktop_draft() {
  check_desktop_draft
  set_fields phase drafted
}

# Polls the draft by its id until the owner publishes it; the notes may be
# edited meanwhile, the files may not. A replaced file is checked again in
# full, so a swapped deb stops the job before any catalog step.
step_desktop_publish_wait() {
  local id release draft sig checked deadline=''
  id=$(field draft_id)
  print_publish_block
  note 'waiting for the Publish click (Ctrl+C pauses; the same command resumes)'
  if [[ -n $PUBLISH_WAIT ]]; then
    deadline=$(($(date +%s) + PUBLISH_WAIT))
  fi
  while :; do
    release=$(gh api "repos/$REPO/releases/$id") || die "cannot read release $id; run the same command again: $(job_command)"
    draft=$(jq -r '.draft | tostring' <<<"$release") || die "cannot read release $id"
    if [[ $draft == false ]]; then
      check_app_published "$release"
      set_fields phase published
      note "published: $(field app_tag) at $(field build_commit)"
      return 0
    fi
    check_draft_fields "$release"
    sig=$(asset_signature "$release")
    checked=$(field draft_assets)
    if [[ $sig != "$checked" ]]; then
      note "the files of draft $id changed since they were checked; checking them again"
      check_app_assets "$release" "$WORK/draft"
      set_fields draft_assets "$sig"
    fi
    if [[ -n $deadline ]] && (($(date +%s) >= deadline)); then
      die "draft $id is not published yet; publish it with the steps above, then run the same command again: $(job_command)"
    fi
    sleep "$POLL_SECONDS"
  done
}

# ----------------------------------------------------------------- driver

apply_retry() { # <phase>
  local phase=$1 head commit verdict run
  case $phase in
    build-failed)
      head=$(main_head)
      commit=$(field build_commit)
      if [[ $head != "$commit" ]]; then
        note "main moved from $commit to $head since the failed build; the job starts fresh instead"
        return 0
      fi
      # A failed draft job may have left a draft, which the new run's own
      # check would only find after the whole build.
      if [[ $KIND == desktop && $RELEASE == true ]]; then
        check_app_tag_unused
      fi
      set_fields build_nonce '' build_dispatched_at '' build_run_id '' build_conclusion '' build_jobs '' phase ready
      note "retrying the build at $commit"
      ;;
    publish-failed)
      verdict=$(release_verdict)
      case $verdict in
        published)
          note 'the release is published and matches the candidate; going on without a retry'
          set_fields phase published
          ;;
        draft*)
          die "a draft is left (release ${verdict#draft }). Delete it by hand in GitHub Releases while it still says Draft, then run --retry again"
          ;;
        *)
          head=$(main_head)
          commit=$(field build_commit)
          [[ $head == "$commit" ]] || die "main moved from $commit to $head; the candidate can no longer be published. Run: $(job_command) --restart"
          check_candidate_age
          run=$(field build_run_id)
          set_fields publish_nonce '' publish_dispatched_at '' publish_run_id '' publish_conclusion '' phase candidate-ready
          note "retrying the publish of build run $run (no rebuild)"
          ;;
      esac
      ;;
    check-failed)
      set_fields check_nonce '' check_dispatched_at '' check_run_id '' check_commit '' check_conclusion '' phase catalog-uploaded
      note 'dispatching a new catalog check'
      ;;
    *) die "--retry applies only after a failed build, publish or catalog check; $JOB is at phase $phase" ;;
  esac
}

# A publish request that no run carries yet may still be on its way: no
# stamp means it was never sent (the stamp is written before the dispatch).
check_publish_window() { # <nonce>
  local at age
  at=$(field publish_dispatched_at)
  if [[ -z $at ]]; then
    return 0
  fi
  [[ $at =~ ^[0-9]+$ ]] || die "the $JOB state holds a bad publish dispatch time: $at"
  age=$(($(date +%s) - at))
  ((age >= PUBLISH_RESTART_WINDOW)) ||
    die "the publish was dispatched ${age}s ago with request $1, and no run carries it yet; GitHub can take minutes to list it. Run $(job_command) to look for it again, or --restart once $PUBLISH_RESTART_WINDOW seconds have passed"
}

# Refused while a publish runs, once anything is published, for a catalog
# operation once it is signed, and while the app's build runs; decided from
# GitHub, not the state.
apply_restart() { # <phase>
  local phase=$1 nonce run found json status tag verdict released draft_id
  if [[ $CATALOG_ONLY == true ]]; then
    case $phase in
      catalog-signed | catalog-uploaded | check-* | checked | committed | done)
        die "this catalog operation is signed; --restart is refused. Run $(job_command) to finish it"
        ;;
    esac
  elif [[ $KIND == desktop ]]; then
    # Once the owner publishes the release, only this job adds it to the
    # catalog: a fresh job would refuse its existing tag.
    case $phase in
      published | catalog-* | check-* | checked | committed | done)
        released=$(field release)
        if [[ $released == true ]]; then
          die "this app release is published; --restart is refused. Run $(job_command) to finish it"
        fi
        ;;
    esac
    draft_id=$(field draft_id)
    if [[ -n $draft_id ]]; then
      json=$(gh api "repos/$REPO/releases/$draft_id") || die "cannot read release $draft_id"
      status=$(jq -r '.draft | tostring' <<<"$json") || die "cannot read release $draft_id"
      [[ $status != false ]] || die "release $draft_id is published; --restart is refused. Run $(job_command) to add it to the catalog"
    fi
    nonce=$(field build_nonce)
    run=$(field build_run_id)
    if [[ -n $nonce && -z $run ]]; then
      found=$(find_run "$DESKTOP_WORKFLOW" "$nonce" 1)
      run=${found%%$'\t'*}
    fi
    if [[ -n $run ]]; then
      json=$(gh run view "$run" -R "$REPO" --json status) || die "cannot read Desktop build run $run"
      status=$(jq -r '.status // ""' <<<"$json") || die "cannot read Desktop build run $run"
      [[ $status == completed ]] || die "Desktop build run $run is in flight; --restart is refused. Wait for it (or cancel it in GitHub Actions), then run --restart again"
    fi
  else
    case $phase in
      publish-dispatched)
        die "a publish run is in flight; --restart is refused. Run $(job_command) to wait for it"
        ;;
      published | catalog-* | check-* | checked | committed | done)
        die "this job is published; --restart is refused. Run $(job_command) to finish it"
        ;;
    esac
    # Whatever commit it ran at: a publish dispatched as main moved carries
    # the request id at the new head, and must not wedge the job.
    nonce=$(field publish_nonce)
    run=$(field publish_run_id)
    if [[ -n $nonce && -z $run ]]; then
      found=$(find_run "$PUBLISH_WORKFLOW" "$nonce" 1)
      run=${found%%$'\t'*}
      if [[ -z $run ]]; then
        check_publish_window "$nonce"
      fi
    fi
    if [[ -n $run ]]; then
      json=$(gh run view "$run" -R "$REPO" --json status) || die "cannot read publish run $run"
      status=$(jq -r '.status // ""' <<<"$json") || die "cannot read publish run $run"
      [[ $status == completed ]] || die "publish run $run is in flight; --restart is refused. Run $(job_command) to wait for it"
    fi
    tag=$(field tag)
    if [[ -n $tag ]]; then
      verdict=$(release_verdict)
      case $verdict in
        published) die "$tag is published; --restart is refused. Run $(job_command) to finish it" ;;
        draft*) die "a draft for $tag is left (release ${verdict#draft }); delete it by hand in GitHub Releases while it still says Draft, then run --restart again" ;;
      esac
    fi
  fi
  archive_job 'restarted with --restart'
  init_state
}

apply_mode() {
  local phase
  phase=$(field phase)
  if [[ $BUILD_ONLY == true ]]; then
    case $phase in
      publish-* | published | catalog-* | check-* | checked | committed | done)
        die "--build-only: $JOB is already past its build (phase $phase); run: $(job_command)"
        ;;
    esac
  fi
  case $MODE in
    retry) apply_retry "$phase" ;;
    restart) apply_restart "$phase" ;;
  esac
  # Stored, so the job stays full when it resumes without the option.
  if [[ $FULL == true ]]; then
    phase=$(field phase)
    case $phase in
      catalog-prepared | catalog-signed | catalog-uploaded | check-* | checked | committed | done)
        die "--full: $JOB has prepared its catalog already (phase $phase); run ./release.sh re-sign for a full check"
        ;;
    esac
    set_fields full true
  fi
}

# Whether <phase> is <stop> or later in a runtime job: yes or no.
phase_reached() { # <phase> <stop>
  local p i=0 at=-1 stop=-1
  local -a list=()
  IFS=' ' read -r -a list <<<"$RUNTIME_PHASES"
  for p in "${list[@]}"; do
    if [[ $p == "$1" ]]; then
      at=$i
    fi
    if [[ $p == "$2" ]]; then
      stop=$i
    fi
    i=$((i + 1))
  done
  ((at >= 0 && stop >= 0)) || die "internal: no runtime phase $1 or $2"
  if ((at >= stop)); then
    printf 'yes\n'
  else
    printf 'no\n'
  fi
}

drive() {
  local phase after reached shared
  while :; do
    phase=$(field phase)
    known_phase "$phase"
    # A pass of a several-job command hands over here, whatever is past it.
    if [[ -n $STOP_AT ]]; then
      reached=$(phase_reached "$phase" "$STOP_AT")
      if [[ $reached == yes ]]; then
        note "$JOB is at phase $phase; the $BATCH_STEP pass goes on to the next job"
        return 0
      fi
    fi
    if [[ $phase == 'done' ]]; then
      break
    fi
    if [[ $phase == candidate-ready && $BUILD_ONLY == true ]]; then
      note "--build-only: the candidate is checked. Publish it within $MAX_CANDIDATE_AGE_DAYS days with: $(job_command)"
      return 0
    fi
    # An app release goes on from its published release through the same
    # catalog phases as a runtime job.
    shared=yes
    if [[ $KIND == desktop ]]; then
      shared=no
      case $phase in
        new) step_desktop_preflight ;;
        bumping) step_desktop_bump ;;
        bump-committed) step_desktop_push_bump ;;
        bumped) step_desktop_ci ;;
        ready) step_desktop_dispatch ;;
        build-dispatched) step_desktop_wait ;;
        build-failed) step_desktop_failed ;;
        built) step_desktop_draft ;;
        drafted) step_desktop_publish_wait ;;
        *) shared=yes ;;
      esac
    fi
    if [[ $shared == yes ]]; then
      case $phase in
        new) step_preflight ;;
        ready) step_dispatch_build ;;
        build-dispatched) step_wait_build ;;
        build-failed) step_build_failed ;;
        candidate-ready) step_dispatch_publish ;;
        publish-dispatched) step_wait_publish ;;
        publish-failed) step_publish_failed ;;
        published) step_catalog_pin ;;
        catalog-pinned) step_catalog_prepare ;;
        catalog-prepared) step_sign ;;
        catalog-signed) step_upload ;;
        catalog-uploaded) step_dispatch_check ;;
        check-dispatched) step_wait_check ;;
        check-failed) step_check_failed ;;
        checked) step_commit ;;
        committed) step_push ;;
        *) die "no step for phase $phase" ;;
      esac
    fi
    after=$(field phase)
    [[ $after != "$phase" ]] || die "internal: phase $phase did not move on"
  done
  if [[ $KIND == desktop && $RELEASE != true ]]; then
    report_desktop
  else
    report_done
  fi
}

usage() {
  cat <<'EOF'
usage: ./release.sh <job> [options]

jobs:
  desktop         build the deb and run its install test (test mode)
  desktop --release <x.y.z>
                  the app release: commit and push the version (Cargo.toml,
                  Cargo.lock, MIN_SEQUENCE), build and check the draft
                  v<x.y.z>, wait while you publish it (this command never
                  does), check the published release, then sign its entry
                  into the catalog. Needs catalog/notes/ck-dev-<x.y.z>.txt
                  committed on main
  php <line>      build, publish and catalog one PHP line (such as 8.5)
  node <major>    build, publish and catalog one Node major (such as 22): the
                  version in build/node/lines/<major>
  nginx | mysql | valkey | mailpit | composer | phpmyadmin | adminer | postgresql
                  build, publish and catalog the version in build/<name>/version
  <runtime job> <runtime job>...
                  several at once, such as valkey mailpit composer phpmyadmin,
                  php 8.5 nginx or node 16 node 18: the up-front checks, builds and publishes
                  of all of them first, then each catalog step in turn. It
                  stops at the first failure, the same command resumes, and a
                  job whose release main's catalog already lists is skipped
  re-sign         sign the same runtime set at the next sequence
  withdraw <name> <version> [--last]
                  sign the next sequence without that version; its release
                  stays. The last version of a name (PHP: of a line; Node: of
                  a major) needs --last
  withdraw app <x.y.z>
                  sign the next sequence without the app entry: apps stop
                  offering that update; its release stays
  restore <name> <version>
                  sign the next sequence with a withdrawn version back, from
                  its still-published release
  status          every job's phase and next action, and who holds the
                  catalog (read-only: no GitHub call, nothing written)

options:
  --build-only    stop once the candidate is built and checked (runtime jobs)
  --retry         dispatch again after a failed build, publish, desktop build
                  or catalog check
  --restart       archive this job's state and start over (refused while a
                  publish or desktop build runs, for ten minutes after a
                  publish request no run carries yet, once anything is
                  published, and once a catalog operation is signed)
  --allow-stale-backports "<reason>"
                  release an end-of-life PHP line although Remi's security
                  branch no longer matches its backports pin (php jobs; the
                  reason is kept in the job's state)
  --full          build the catalog by downloading and measuring every
                  release again, instead of carrying the served catalog's
                  entries as signed (runtime jobs, desktop --release,
                  withdraw, restore; a re-sign always does). Needed once the
                  served catalog has expired; refused once the catalog is
                  prepared

--build-only, --retry, --restart, --full and --allow-stale-backports go with one
job at a time.

A runtime version must be newer than the catalog's of its line, and a dated
build (such as 8.5.13-20261227-01) goes in only once the catalog offers app
1.0.0 or newer; both are checked before anything is dispatched.

After a green catalog check, every job but a test-mode desktop build commits
the two catalog files and the rewritten RELEASES.md with the message
"chore(catalog): catalog sequence N (...)" and pushes that commit to main,
never forced. It does so only from a clean checkout on main at the commit the
catalog was prepared at; otherwise it stops and prints the commands to do it
by hand. An app release first commits "App version <x.y.z>" the same way.
Every catalog keeps the app entry as published, except the app release's own
and withdraw app. CI does not run on a catalog commit; the run of the commit
below it speaks for it.

A new runtime release holds exactly the active platforms of
catalog/platforms.json; releases already in the catalog keep theirs.
The same command resumes a job at any phase. State: ~/ck-release-work/jobs/.
EOF
}

# A finished catalog job from before the command pushed for you, judged from
# the local checkout only: "on-main <sha>" when HEAD's committed catalog has
# reached <target>, neither catalog file differs from it and HEAD is not ahead
# of origin/main; "pending" when not; "unknown" when git cannot tell.
legacy_on_main() { # <target sequence>
  local target=$1 committed sequence status ahead head
  if ! committed=$(git show HEAD:catalog/catalog-v1.json 2>/dev/null) ||
    ! sequence=$(jq -r '.payload | @base64d | fromjson | .sequence | tostring' <<<"$committed" 2>/dev/null) ||
    ! status=$(git status --porcelain 2>/dev/null) ||
    ! ahead=$(git rev-list --count origin/main..HEAD 2>/dev/null) ||
    ! head=$(git rev-parse HEAD 2>/dev/null); then
    printf 'unknown\n'
    return 0
  fi
  if [[ ! $sequence =~ ^[0-9]+$ || ! $target =~ ^[0-9]+$ || ! $ahead =~ ^[0-9]+$ ]]; then
    printf 'unknown\n'
  elif ((sequence >= target && ahead == 0)) && [[ $status != *catalog/payload-v1.json* && $status != *catalog/catalog-v1.json* ]]; then
    printf 'on-main %s\n' "$head"
  else
    printf 'pending\n'
  fi
}

# Read-only: no GitHub call, no folder created, nothing archived.
show_status() {
  local file found=false owner legacy target
  printf 'Release jobs in %s:\n' "$JOBS_DIR"
  for file in "$JOBS_DIR"/*.json; do
    [[ -f $file ]] || continue
    found=true
    legacy=''
    if jq -e '.phase == "done" and .kind != "desktop" and (.catalog_push_commit // "") == ""' "$file" >/dev/null 2>&1; then
      target=$(jq -r '.target_sequence // "" | tostring' "$file") || die "cannot read $file"
      legacy=$(legacy_on_main "$target")
    fi
    jq -r --arg state_version "$STATE_VERSION" --arg legacy "$legacy" "$JQ_COMMAND"'
      def run($key): .[$key] // "" | tostring | if . == "" then "?" else . end;
      command as $c | (.phase // "") as $p |
      (if (.version | tostring) != $state_version then
         "an older state (version \(.version // "?")); the next run of its job archives it"
       elif $p == "new" then "run \($c); it starts with the up-front checks"
       elif $p == "ready" then "run \($c) to dispatch the build"
       elif $p == "build-dispatched" then "run \($c) to wait for build run \(run("build_run_id"))"
       elif $p == "build-failed" then
         "build run \(run("build_run_id")) ended with \(run("build_conclusion")); push a fix, or run \($c) --retry"
       elif $p == "candidate-ready" then
         "run \($c) to publish build run \(run("build_run_id")) (within 7 days of \(run("build_created_at")))"
       elif $p == "publish-dispatched" then "run \($c) to wait for publish run \(run("publish_run_id"))"
       elif $p == "publish-failed" then
         "publish run \(run("publish_run_id")) ended with \(run("publish_conclusion")); run \($c) to see what GitHub holds"
       elif $p == "published" or $p == "catalog-pinned" then "run \($c) to prepare the catalog"
       elif $p == "catalog-prepared" then
         "sign catalog/payload-v1.json (sequence \(run("target_sequence"))), or run \($c): it signs with key A when it can"
       elif $p == "catalog-signed" then "run \($c) to upload the signed catalog"
       elif $p == "catalog-uploaded" then "run \($c) to dispatch the catalog check"
       elif $p == "check-dispatched" then "run \($c) to wait for catalog check run \(run("check_run_id"))"
       elif $p == "check-failed" then
         "catalog check run \(run("check_run_id")) ended with \(run("check_conclusion")); run \($c) --retry"
       elif $p == "checked" then
         "run \($c) to commit and push catalog/payload-v1.json, catalog/catalog-v1.json and RELEASES.md (sequence \(run("target_sequence")))"
       elif $p == "committed" then "run \($c) to push catalog commit \(run("catalog_push_commit")) to main"
       elif $p == "bumping" then "run \($c) to commit the version files (Cargo.toml, Cargo.lock, MIN_SEQUENCE)"
       elif $p == "bump-committed" then "run \($c) to push version commit \(run("bump_commit")) to main"
       elif $p == "bumped" then "run \($c) to wait for CI at \(run("build_commit")) and build"
       elif $p == "built" then "run \($c) to check the draft"
       elif $p == "drafted" then
         "publish the draft \(run("draft_url")) by hand, with \($c) running: it checks the draft as it waits, then the published release, then signs the catalog"
       elif $p == "done" and .kind == "desktop" and .release != "true" then
         "nothing; to release the next version: ./release.sh desktop --release <x.y.z>"
       elif $p == "done" and (.catalog_push_commit // "") != "" then
         "nothing to do; sequence \(run("target_sequence")) is on main at \(run("catalog_push_commit"))"
       elif $p == "done" and ($legacy | startswith("on-main ")) then
         "nothing to do; sequence \(run("target_sequence")) is on main at \($legacy | ltrimstr("on-main "))"
       elif $p == "done" and $legacy == "pending" then
         "run \($c) to commit and push catalog/payload-v1.json, catalog/catalog-v1.json and RELEASES.md (sequence \(run("target_sequence")))"
       elif $p == "done" then
         "check that main holds sequence \(run("target_sequence")); if it does not, run \($c) to commit and push the two catalog files and RELEASES.md"
       else "unknown phase; check the state file" end) as $next |
      "  \(.job // "?"): \(if $p == "" then "?" else $p end) (\($c), updated \(run("updated_at")))\n    next: \($next)"
    ' "$file" || die "cannot read $file"
  done
  if [[ $found == false ]]; then
    printf '  no jobs\n'
  fi
  if [[ -f $MARKER ]]; then
    owner=$(cat -- "$MARKER") || die "cannot read $MARKER"
    printf 'Catalog marker: held by %s (no other job prepares, signs or uploads the catalog until it uploads)\n' "$owner"
  else
    printf 'Catalog marker: free\n'
  fi
  if [[ -f $LEGACY_STATE ]]; then
    printf 'The old conductor state %s is still there; the next job archives it\n' "$LEGACY_STATE"
  fi
}

# ------------------------------------------------------- several jobs

# A pass of a several-job command skips a job whose release the catalog
# committed at HEAD already lists, unless the job is still taking that very
# release to main (committed but not pushed, for one).
skip_if_released() {
  local tag version payload listed state_tag state_phase
  if [[ $KIND == php ]]; then
    build_ck
  fi
  version=$(target_version)
  tag="$KIND-$version"
  if [[ -f $STATE_FILE ]]; then
    state_tag=$(jq -r '.tag // ""' "$STATE_FILE") || die "cannot read $STATE_FILE"
    state_phase=$(jq -r '.phase // ""' "$STATE_FILE") || die "cannot read $STATE_FILE"
    if [[ $state_tag == "$tag" && $state_phase != 'done' ]]; then
      return 0
    fi
  fi
  payload=$(git show HEAD:catalog/payload-v1.json) || die 'cannot read the committed catalog/payload-v1.json'
  listed=$(jq -r --arg tag "$tag" 'any(.runtimes[]; "\(.name)-\(.version)" == $tag)' <<<"$payload") ||
    die 'cannot read the committed catalog/payload-v1.json'
  if [[ $listed == true ]]; then
    note "$tag is already released (main's catalog lists it); skipping job $JOB"
    exit 0
  fi
}

batch_args() { # <job> -> its command words, one per line
  if [[ $1 == php-* || $1 == node-* ]]; then
    printf '%s\n%s\n' "${1%%-*}" "${1#*-}"
  else
    printf '%s\n' "$1"
  fi
}

batch_words() { # <job>... -> the jobs as the command names them, on one line
  local job words='' args
  for job in "$@"; do
    args=$(batch_args "$job")
    words+="${words:+ }${args//$'\n'/ }"
  done
  printf '%s\n' "$words"
}

# Names what each job reached, and stops the command.
batch_stopped() { # <pass> <index of the failed job> <job>...
  local pass=$1 index=$2 failed before after
  shift 2
  local -a jobs=("$@")
  failed=${jobs[$index]}
  before=$(batch_words "${jobs[@]:0:index}")
  after=$(batch_words "${jobs[@]:index+1}")
  if [[ $pass == catalog ]]; then
    printf 'BATCH STOPPED: %s failed in its catalog step.\n' "$failed"
    printf '  released: %s\n' "${before:-none}"
    printf '  failed:   %s\n' "$failed"
    printf '  left:     %s\n' "${after:-none}${after:+ (published, each waiting for its catalog step)}"
  else
    printf 'BATCH STOPPED: %s failed in the %s pass, before any catalog step.\n' "$failed" "$pass"
    printf '  passed:   %s\n' "${before:-none}"
    printf '  failed:   %s\n' "$failed"
    printf '  not yet:  %s\n' "${after:-none}"
  fi
  printf 'Fix what the error above names, then run the same command again; each job resumes where it stopped: ./release.sh %s\n' \
    "$(batch_words "${jobs[@]}")"
  exit 1
}

# Several runtime jobs in one command. Each pass runs every job as its own
# command, with its own state and lock: the up-front checks of all (one CI
# wait, since they share main's head), every build, every publish; main stays
# at the head the builds were made at. Then each job's catalog step in turn,
# each pushing main on before the next one pins to it.
run_batch() { # <job>...
  local pass i status args
  local -a jobs=("$@") words=()
  for pass in check dispatch publish catalog; do
    for i in "${!jobs[@]}"; do
      args=$(batch_args "${jobs[$i]}")
      mapfile -t words <<<"$args"
      note "${jobs[$i]}: the $pass pass"
      status=0
      bash "$ROOT/release.sh" "${words[@]}" "--batch=$pass" || status=$?
      if ((status != 0)); then
        batch_stopped "$pass" "$i" "${jobs[@]}"
      fi
    done
  done
  printf 'BATCH DONE: %s are released (or were already).\n' "$(batch_words "${jobs[@]}")"
}

batch_main() { # <command words>...
  local word job
  local -a jobs=()
  while (($# > 0)); do
    word=$1
    shift
    case $word in
      php)
        if (($# == 0)) || [[ ! $1 =~ ^[0-9]+\.[0-9]+$ ]]; then
          die 'php takes its line in a several-job command, such as: ./release.sh php 8.5 nginx'
        fi
        word="php-$1"
        shift
        ;;
      node)
        if (($# == 0)) || [[ ! $1 =~ ^[1-9][0-9]*$ ]]; then
          die 'node takes its major in a several-job command, such as: ./release.sh node 16 node 18'
        fi
        word="node-$1"
        shift
        ;;
      nginx | mysql | valkey | mailpit | composer | phpmyadmin | adminer | postgresql) ;;
      --build-only | --retry | --restart | --full | --allow-stale-backports)
        die "$word goes with one job at a time: ./release.sh <job> $word"
        ;;
      --*) die "not an option of a several-job command: $word" ;;
      *) die "not a runtime job: $word (php <line>, node <major>, nginx, mysql, valkey, mailpit, composer, phpmyadmin, adminer or postgresql)" ;;
    esac
    for job in "${jobs[@]}"; do
      [[ $job != "$word" ]] || die "job $word is named twice"
    done
    jobs+=("$word")
  done
  run_batch "${jobs[@]}"
}

main() {
  local command=${1:-} arg named=0
  # Two runtime jobs or more make one several-job command.
  for arg in "$@"; do
    if [[ $arg =~ $RUNTIME_KIND_RE ]]; then
      named=$((named + 1))
    fi
  done
  if [[ $command =~ $RUNTIME_KIND_RE ]] && ((named > 1)); then
    batch_main "$@"
    return 0
  fi
  if (($# > 0)); then
    shift
  fi
  case $command in
    php)
      if (($# == 0)) || [[ $1 == --* ]]; then
        die 'usage: ./release.sh php <line> [--build-only] [--retry | --restart] [--allow-stale-backports "<reason>"]'
      fi
      LINE=$1
      shift
      [[ $LINE =~ ^[0-9]+\.[0-9]+$ ]] || die "not a PHP line: $LINE (such as 8.5)"
      KIND=php JOB="php-$LINE"
      ;;
    node)
      if (($# == 0)) || [[ $1 == --* ]]; then
        die 'usage: ./release.sh node <major> [--build-only] [--retry | --restart] (such as node 22)'
      fi
      LINE=$1
      shift
      # Checked before the major reaches a path.
      [[ $LINE =~ ^[1-9][0-9]*$ ]] || die "not a Node major: $LINE (such as 22)"
      KIND=node JOB="node-$LINE"
      ;;
    nginx | mysql | valkey | mailpit | composer | phpmyadmin | adminer | postgresql) KIND=$command JOB=$command ;;
    desktop)
      KIND=desktop JOB=desktop
      if (($# > 0)) && [[ $1 == --release ]]; then
        if (($# < 2)) || [[ $2 == --* ]]; then
          die 'usage: ./release.sh desktop --release <x.y.z> (such as 0.3.0)'
        fi
        RELEASE=true TARGET_VERSION=$2
        shift 2
      fi
      ;;
    re-sign) KIND=re-sign JOB=catalog-op ;;
    withdraw | restore)
      if (($# < 2)) || [[ $1 == --* || $2 == --* ]]; then
        die "usage: ./release.sh $command <name> <version> (such as php 8.5.13-ck3 or php 8.5.13-20261227-01)"
      fi
      TARGET_NAME=$1 TARGET_VERSION=$2
      shift 2
      KIND=$command JOB=catalog-op
      ;;
    status)
      (($# == 0)) || die 'usage: ./release.sh status'
      need jq
      show_status
      return 0
      ;;
    -h | --help | help)
      usage
      return 0
      ;;
    *)
      usage >&2
      die "unknown job: ${command:-none}"
      ;;
  esac
  while (($# > 0)); do
    arg=$1
    shift
    case $arg in
      --allow-stale-backports)
        [[ $KIND == php ]] || die '--allow-stale-backports is for php jobs'
        if (($# == 0)) || [[ -z $1 || $1 == --* ]]; then
          die 'the reason goes right after it: ./release.sh php <line> --allow-stale-backports "<reason>"'
        fi
        STALE_BACKPORTS_REASON=$1
        shift
        ;;
      --build-only)
        [[ $KIND =~ $RUNTIME_KIND_RE ]] || die '--build-only is for runtime jobs'
        BUILD_ONLY=true
        ;;
      --release)
        [[ $KIND == desktop ]] || die '--release is for the desktop job'
        die 'the version goes right after --release: ./release.sh desktop --release <x.y.z>'
        ;;
      --last)
        [[ $KIND == withdraw ]] || die '--last is for withdraw'
        LAST=true
        ;;
      --full)
        case $KIND in
          # A re-sign measures every release anyway.
          re-sign) ;;
          withdraw | restore) FULL=true ;;
          desktop)
            [[ $RELEASE == true ]] || die '--full is for desktop --release, runtime jobs, withdraw and restore; a test-mode build signs no catalog'
            FULL=true
            ;;
          *) FULL=true ;;
        esac
        ;;
      --retry | --restart)
        [[ -z $MODE ]] || die '--retry and --restart go one at a time'
        MODE=${arg#--}
        ;;
      # Given only by a several-job command, to run this job for one pass.
      --batch=check | --batch=dispatch | --batch=publish | --batch=catalog)
        [[ $KIND =~ $RUNTIME_KIND_RE ]] || die "unknown option: $arg"
        BATCH_STEP=${arg#--batch=}
        ;;
      *) die "unknown option: $arg" ;;
    esac
  done
  case $BATCH_STEP in
    '') ;;
    check) STOP_AT=ready ;;
    dispatch) STOP_AT=build-dispatched ;;
    publish) STOP_AT=published ;;
    catalog) STOP_AT='' ;;
  esac
  if [[ -n $BATCH_STEP && ($BUILD_ONLY == true || -n $MODE || $FULL == true) ]]; then
    die '--build-only, --retry, --restart and --full go with one job at a time'
  fi
  if [[ $KIND == desktop && $RELEASE != true ]]; then
    need gh jq git sha256sum od awk sed mktemp flock
  else
    need gh jq git cargo sha256sum cmp openssl od awk sed mktemp flock
  fi
  # A missing or broken catalog/platforms.json refuses every job here, before
  # anything is read from GitHub or dispatched.
  bash build/platforms.sh active >/dev/null || die 'cannot read catalog/platforms.json (build/platforms.sh active)'
  if [[ $KIND =~ $RUNTIME_KIND_RE ]]; then
    PLATFORMS=$(runtime_platforms "$KIND")
  fi
  configure_job
  lock_job
  if [[ -n $BATCH_STEP ]]; then
    skip_if_released
  fi
  load_state
  apply_mode
  drive
}

main "$@"
