#!/usr/bin/env bash
# release-draft.sh preflight|create|upload|verify-assets|report
#
# The app release of desktop-build.yml (D33): one DRAFT release v<version>
# holding the deb and SHA256SUMS. It never publishes and never deletes;
# publishing (and ticking "Set as the latest release") is the owner's click
# in the GitHub page (build/deb/README.md).
#
# Inputs, from the workflow's environment:
#   GITHUB_REPOSITORY, GITHUB_SHA, GITHUB_REF, GITHUB_RUN_ID,
#   GITHUB_RUN_ATTEMPT, GITHUB_SERVER_URL, RUNNER_TEMP   (set by Actions)
#   GH_TOKEN         the job's token (contents: write)
#   COMMIT           this run's commit; must equal GITHUB_SHA on main
#   VERSION          the deb's plain x.y.z version
#   RELEASE_DIR      the folder holding exactly the deb and SHA256SUMS
#   ATTESTATION_URL  (create) the attestation of the deb
#
# GitHub can give a draft an untagged-* name, so only the ID the creation
# returns is used afterwards, and each step checks the draft is still ours
# (its ID, draft state, commit and the run marker in its notes).
set -euo pipefail

die() {
    printf 'release-draft: error: %s\n' "$*" >&2
    exit 1
}

for cmd in gh jq sha256sum cmp; do
    command -v "$cmd" >/dev/null 2>&1 || die "missing command: $cmd"
done

[[ ${GITHUB_REPOSITORY:-} =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "invalid repository"
[[ ${COMMIT:-} =~ ^[0-9a-f]{40}$ && $COMMIT = "${GITHUB_SHA:-}" && ${GITHUB_REF:-} = refs/heads/main ]] ||
    die "not on main at this run's commit"
[[ ${GITHUB_RUN_ID:-} =~ ^[1-9][0-9]*$ && ${GITHUB_RUN_ATTEMPT:-} =~ ^[1-9][0-9]*$ ]] ||
    die "invalid workflow run"
[[ ${VERSION:-} =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
    die "VERSION is not a plain x.y.z version"
[[ -n ${RELEASE_DIR:-} && -d $RELEASE_DIR ]] || die "RELEASE_DIR is not a folder"
# The notes hand the owner curl commands built from it.
[[ ${GITHUB_SERVER_URL:-} = https://github.com ]] || die "GITHUB_SERVER_URL is not https://github.com"

tag="v$VERSION"
# The shown version (1.0.1 -> 1.00.001, as ck_core::branding::display_version);
# the tag and the deb keep the plain one. release.sh checks this title.
IFS=. read -r major minor patch <<<"$VERSION"
shown=$(printf '%s.%02d.%03d' "$major" "$minor" "$patch")
title="CK Dev $shown"
deb_name="ck-dev_${VERSION}_amd64.deb"
repo="repos/$GITHUB_REPOSITORY"
state="${RUNNER_TEMP:?}/release-draft"
digits='^[1-9][0-9]*$'

# The release set: exactly the deb and SHA256SUMS, and the sums match.
check_set() {
    local names
    names=$(cd "$RELEASE_DIR" && find . -mindepth 1 -maxdepth 1 -print | sed 's#^\./##' | LC_ALL=C sort)
    [[ $names = "$(printf '%s\n%s' SHA256SUMS "$deb_name")" ]] ||
        die "the release folder must hold exactly $deb_name and SHA256SUMS"
    [[ -f $RELEASE_DIR/$deb_name && ! -L $RELEASE_DIR/$deb_name &&
        -f $RELEASE_DIR/SHA256SUMS && ! -L $RELEASE_DIR/SHA256SUMS ]] ||
        die "the release files must be regular files"
    (cd "$RELEASE_DIR" && sha256sum --check --strict --quiet SHA256SUMS) ||
        die "SHA256SUMS does not match the deb"
}

marker() {
    printf '<!-- ck-dev-app-release:%s/%s:%s -->\n' "$GITHUB_RUN_ID" "$GITHUB_RUN_ATTEMPT" "$tag"
}

recorded_id() {
    local id
    id=$(cat "$state/id")
    [[ $id =~ $digits ]] || die "invalid recorded release ID"
    printf '%s\n' "$id"
}

# Reads a release reply on stdin; true when it is this run's draft.
is_our_draft() {
    local id=$1
    jq -e --arg id "$id" --arg tag "$tag" --arg commit "$COMMIT" --arg marker "$(marker)" '
        (.id | tostring) == $id and .draft == true and .target_commitish == $commit and
        (.tag_name == $tag or .tag_name == "" or .tag_name == null or
          ((.tag_name // "") | test("^untagged-[0-9a-f]+$"))) and
        ((.body | split("\n")) | index($marker) != null)
    ' >/dev/null
}

read_draft() {
    local id=$1 reply
    reply=$(gh api "$repo/releases/$id") || return 1
    is_our_draft "$id" <<<"$reply" || return 1
    printf '%s\n' "$reply"
}

# matching-refs is a prefix match (v1.0.0 also lists v1.0.0-rc1); only an
# exact ref counts, and an unreadable answer fails closed.
no_tag() {
    gh api "$repo/git/matching-refs/tags/$tag" |
        jq -e --arg ref "refs/tags/$tag" 'type == "array" and all(.[]; .ref != $ref)' >/dev/null ||
        die "tag $tag exists already, or its absence cannot be confirmed"
}

preflight() {
    local releases
    check_set
    # Drafts included: the job's token can see them. A leftover draft may list
    # a temporary tag; its title is still ours.
    releases=$(gh api "$repo/releases?per_page=100" --paginate \
        --jq '.[] | [.tag_name, (if .draft then .name else "" end)] | @tsv')
    if awk -F '\t' -v tag="$tag" -v title="$title" \
        '$1 == tag || $2 == title { found = 1 } END { exit !found }' <<<"$releases"; then
        die "a release or draft for $tag already exists; app releases are never replaced"
    fi
    no_tag
    echo "No release, draft or tag $tag exists yet"
}

create() {
    local notes reply id sha
    [[ ${ATTESTATION_URL:-} =~ ^https:// ]] || die "ATTESTATION_URL is not set"
    check_set
    no_tag
    mkdir -m 700 "$state"
    sha=$(awk -v name="$deb_name" '$2 == name || $2 == "*" name { print $1 }' "$RELEASE_DIR/SHA256SUMS")
    [[ $sha =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS has no line for $deb_name"
    notes="$state/notes.md"
    {
        echo "CK Dev $shown for Linux x86_64: Ubuntu 24.04 and other Debian-based systems."
        echo
        echo "## Install"
        echo
        echo "Download both files below into one folder (the commands do it for you), then check and install:"
        echo
        echo '```sh'
        echo "cd ~/Downloads"
        echo "curl -fLO $GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/download/$tag/$deb_name"
        echo "curl -fLO $GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/download/$tag/SHA256SUMS"
        echo "sha256sum --check SHA256SUMS   # prints: $deb_name: OK"
        echo "sudo apt install ./$deb_name"
        echo '```'
        echo
        echo "apt may print a notice that the download is performed unsandboxed as root because \`_apt\` cannot read your home folder; it is harmless."
        echo
        echo "The package installs the window (\`ck-desktop\`, in the app menu as CK Dev) and the \`ck\` command. Runtimes (PHP, Nginx, MySQL) are downloaded on demand from the signed catalog."
        echo
        echo "## Upgrade"
        echo
        echo "From CK Dev 0.3.0 on, the app updates itself: **About → Update**, one password prompt; it then reopens on the new version and restarts the engine."
        echo
        echo "From 0.1.0 or 0.2.0, which cannot update themselves, install this package once by hand with the Install commands above (\`sudo apt install ./$deb_name\` installs it over the old one). Running services keep running; the window then offers **Restart the engine**."
        echo
        echo "## Uninstall"
        echo
        echo "1. In the window: **About → Remove CK Dev from this computer** (in 0.1.0 and 0.2.0: Settings) (stops the engine, takes the CA out of your browsers, removes the start-at-login entry and, if you choose, your data)."
        echo "2. \`sudo apt remove ck-dev\` (stops every user's engine and removes the CA from the system store and the \`.test\` block from \`/etc/hosts\`)."
        echo
        echo "Details, including how to remove a leftover hosts block by hand: $GITHUB_SERVER_URL/$GITHUB_REPOSITORY/blob/$COMMIT/build/deb/README.md"
        echo
        echo "## Verify"
        echo
        echo "- SHA256 of \`$deb_name\`: \`$sha\`"
        echo "- Attestation: $ATTESTATION_URL"
        echo "- \`gh attestation verify $deb_name --repo $GITHUB_REPOSITORY --signer-workflow $GITHUB_REPOSITORY/.github/workflows/desktop-build.yml --source-ref refs/heads/main\`"
        echo "- Build run: $GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
        echo "- Commit: $COMMIT"
        echo
        echo "The checksum proves the download is complete and unchanged; the attestation proves the deb was built by this repository's workflow."
        echo
        marker
    } >"$notes"
    # A draft only. make_latest asks GitHub to make it the latest release once
    # the owner publishes it; the runbook still has the owner tick "Set as the
    # latest release", because the update notice of 0.1.0 and 0.2.0 reads that
    # address.
    reply=$(gh api "$repo/releases" --method POST -F draft=true -f make_latest=true \
        -f "tag_name=$tag" -f "target_commitish=$COMMIT" -f "name=$title" -F "body=@$notes")
    id=$(jq -er '.id | select(type == "number")' <<<"$reply")
    [[ $id =~ $digits ]] || die "invalid release ID in the creation reply"
    printf '%s\n' "$id" >"$state/id"
    is_our_draft "$id" <<<"$reply" || die "unexpected creation reply for $tag (ID $id)"
    echo "Draft $id for $tag"
}

upload() {
    local id file name
    check_set
    id=$(recorded_id)
    read_draft "$id" >/dev/null || die "cannot confirm draft $id is ours"
    for name in "$deb_name" SHA256SUMS; do
        file="$RELEASE_DIR/$name"
        gh api "https://uploads.github.com/$repo/releases/$id/assets?name=$name" --method POST \
            -H 'Content-Type: application/octet-stream' --input "$file" >/dev/null
    done
}

# What was uploaded must be byte for byte what was checked: exactly the two
# names, each digest and each downloaded file equal to the local one.
verify_assets() {
    local id reply rows asset_id name asset_state digest hash fetched count
    check_set
    id=$(recorded_id)
    reply=$(read_draft "$id") || die "cannot confirm draft $id is ours"
    rows=$(jq -er '
        .assets | select(type == "array") | .[] | [.id, .name, .state, .digest] |
        select(.[0] | type == "number") | select(.[1] | type == "string") | @tsv
    ' <<<"$reply")
    count=$(jq -r '.assets | length' <<<"$reply")
    [[ $count = 2 && $(wc -l <<<"$rows" | tr -d ' ') = 2 ]] ||
        die "the draft must hold exactly two assets, found $count"
    fetched="$state/fetched"
    mkdir -p "$fetched"
    while IFS=$'\t' read -r asset_id name asset_state digest; do
        [[ $asset_id =~ $digits && ($name = "$deb_name" || $name = SHA256SUMS) &&
            $asset_state = uploaded && ! -e $fetched/$name ]] ||
            die "unexpected or duplicate asset '$name' on the draft"
        gh api "$repo/releases/assets/$asset_id" -H 'Accept: application/octet-stream' >"$fetched/$name"
        hash=$(sha256sum "$RELEASE_DIR/$name" | awk '{ print $1 }')
        [[ $digest = "sha256:$hash" ]] || die "the digest GitHub reports for $name does not match"
        cmp -s "$RELEASE_DIR/$name" "$fetched/$name" || die "the downloaded $name differs from the checked file"
    done <<<"$rows"
    echo "Draft $id holds exactly the checked $deb_name and SHA256SUMS"
}

report() {
    local id reply
    [[ -f $state/id ]] || {
        echo "No draft was created."
        return 0
    }
    if ! id=$(recorded_id) || ! reply=$(gh api "$repo/releases/$id"); then
        echo "Cannot confirm the state of the draft for $tag; check GitHub Releases by hand." >&2
        return 1
    fi
    if is_our_draft "$id" <<<"$reply"; then
        echo "Draft $id for $tag remains. Delete it by hand in GitHub Releases (only while GitHub still labels it Draft) before retrying."
    else
        echo "Release $id for $tag is no longer this run's draft; check GitHub Releases by hand." >&2
        return 1
    fi
}

case "${1:-}" in
    preflight) preflight ;;
    create) create ;;
    upload) upload ;;
    verify-assets) verify_assets ;;
    report) report ;;
    *) die "usage: release-draft.sh preflight|create|upload|verify-assets|report" ;;
esac
