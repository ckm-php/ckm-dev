#!/bin/sh
# Collects the licence notices of everything the CK Dev deb ships into
# build/notices/THIRD-PARTY-NOTICES.txt, one section per package: every crate
# linked into the app (ck-desktop) or the CLI (ck), then the font and icon set
# bundled into the window's UI (Inter, lucide).
# `tauri build` runs this before bundling (build.beforeBundleCommand), and the
# deb maps the result to /usr/share/doc/ck-dev/copyright. Workspace members are
# skipped: they are this project's own MIT code, named in the header instead.
#
# Fails if a shipped crate declares no licence in its Cargo manifest, or if the
# UI packages' licence files are missing, because a distribution we cannot
# describe is a distribution we do not ship.
set -eu

fail() {
    printf 'collect-notices: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 0 ] || fail "no arguments expected"

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || fail "cannot find the repo root"
command -v cargo >/dev/null 2>&1 || export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null 2>&1 || fail "cargo is required"
command -v jq >/dev/null 2>&1 || fail "jq is required"

out="$root/build/notices/THIRD-PARTY-NOTICES.txt"
tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/ck_notices.XXXXXX") || fail "cannot create a temporary folder"
trap 'rm -rf "$tmp_dir"' EXIT INT TERM

# One package per line: name, version, declared licence, in-workspace flag.
# The licence is the manifest's field; the licence *file* is located per package
# below, because that is the text the notice must actually carry.
cargo metadata --format-version 1 --locked --manifest-path "$root/Cargo.toml" >"$tmp_dir/meta.json" ||
    fail "cargo metadata failed"

jq -r --arg root "$root" '
    .packages[]
    | [.name, .version, (.license // "MISSING"),
       (if (.manifest_path | startswith($root + "/")) then "1" else "0" end)]
    | @tsv
' "$tmp_dir/meta.json" >"$tmp_dir/table.tsv" || fail "jq could not read the metadata"

# The shipped dependency set: what `cargo tree --edges normal` resolves for
# both shipped binaries, the app and the CLI (with its default features, as
# beforeBundleCommand builds it). Normal edges only: build and dev
# dependencies never leave the build machine, so their notices do not travel
# with the binaries.
cargo tree -p ck-desktop -p ck-cli --edges normal --prefix none --locked --manifest-path "$root/Cargo.toml" |
    sed 's/ (.*//' |
    awk 'NF {print $1, substr($2, 2)}' |
    sort -u >"$tmp_dir/deps.txt" || fail "cargo tree failed"

[ -s "$tmp_dir/deps.txt" ] || fail "no dependencies found for ck-desktop and ck-cli"

project_version=$(awk -F '\t' '$1 == "ck-desktop" {print $2; exit}' "$tmp_dir/table.tsv")
[ -n "$project_version" ] || fail "ck-desktop is not in the metadata"

# The registry sources of every crate version this machine has built. A crate
# with no extracted source is unusual but not fatal: the script warns and falls
# back to the manifest's declared licence rather than inventing a file.
registry_dirs=''
for dir in "$HOME"/.cargo/registry/src/*/; do
    [ -d "$dir" ] && registry_dirs="$registry_dirs $dir"
done
[ -n "$registry_dirs" ] || fail "no cargo registry sources in ~/.cargo/registry/src"

# The workspace crates in the shipped set, named in the header: they are CK
# Dev's own code, under the project licence.
workspace_crates=$(while read -r name version; do
    awk -F '\t' -v n="$name" -v v="$version" '$1 == n && $2 == v && $4 == "1" {print n}' "$tmp_dir/table.tsv"
done <"$tmp_dir/deps.txt" | LC_ALL=C sort -u | paste -sd ',' - | sed 's/,/, /g')
[ -n "$workspace_crates" ] || fail "no workspace crate in the shipped set"

{
    printf 'CK Dev %s\n' "$project_version"
    printf 'Copyright (c) 2026 Set Maw Htay. Licensed under the MIT License.\n\n'
    cat "$root/LICENSE"
    printf '\nThis package also contains third-party software, listed below with\n'
    printf 'the licence each package declares. The workspace crates (%s)\n' "$workspace_crates"
    printf 'are part of CK Dev and covered by the licence above.\n'
} >"$out"

missing=0
ours=0
while read -r name version; do
    row=$(awk -F '\t' -v n="$name" -v v="$version" '$1 == n && $2 == v {print; exit}' "$tmp_dir/table.tsv")
    [ -n "$row" ] || fail "$name $version is in the tree but not in the metadata"
    licence=$(printf '%s' "$row" | awk -F '\t' '{print $3}')
    in_workspace=$(printf '%s' "$row" | awk -F '\t' '{print $4}')

    if [ "$in_workspace" = "1" ]; then
        ours=$((ours + 1))
        continue
    fi
    if [ "$licence" = "MISSING" ]; then
        printf 'collect-notices: %s %s declares no licence\n' "$name" "$version" >&2
        missing=$((missing + 1))
        continue
    fi

    {
        printf '\n%s\n' '------------------------------------------------------------------------'
        printf '%s %s -- %s\n' "$name" "$version" "$licence"
        printf '%s\n\n' '------------------------------------------------------------------------'
    } >>"$out"

    crate_dir=''
    for registry in $registry_dirs; do
        if [ -d "$registry$name-$version" ]; then
            crate_dir=$registry$name-$version
            break
        fi
    done

    if [ -n "$crate_dir" ]; then
        licence_files=$(find "$crate_dir" -maxdepth 1 -type f \
            \( -iname 'LICEN[SC]E*' -o -iname 'UNLICENSE*' -o -iname 'COPYING*' -o -iname 'NOTICE*' -o -iname 'COPYRIGHT*' \) |
            LC_ALL=C sort)
    else
        printf 'collect-notices: no extracted source for %s %s; using its declared licence only\n' \
            "$name" "$version" >&2
        licence_files=''
    fi
    if [ -n "$licence_files" ]; then
        printf '%s\n' "$licence_files" | while IFS= read -r file; do
            {
                printf '[%s]\n\n' "$(basename "$file")"
                cat "$file"
                printf '\n'
            } >>"$out"
        done
    else
        printf 'This crate ships no licence file; its manifest declares: %s\n\n' "$licence" >>"$out"
    fi
done <"$tmp_dir/deps.txt"

[ "$missing" -eq 0 ] || fail "$missing shipped package(s) declare no licence; refusing to write incomplete notices"

# The UI bundles the Inter font and lucide's icons into the window's assets.
# Each must carry its licence file and the licence we expect; a change of
# either is a change to review, not to ship silently.
ui_modules="$root/apps/desktop/node_modules"
ui_packages='@fontsource-variable/inter OFL-1.1
lucide-react ISC'
ui_count=0
while read -r package expected; do
    dir="$ui_modules/$package"
    [ -f "$dir/package.json" ] || fail "$package is not installed in apps/desktop (run pnpm install)"
    [ -f "$dir/LICENSE" ] || fail "$package ships no LICENSE file"
    version=$(jq -er '.version' "$dir/package.json") || fail "$package has no version"
    licence=$(jq -er '.license' "$dir/package.json") || fail "$package declares no licence"
    [ "$licence" = "$expected" ] || fail "$package declares $licence, expected $expected"
    {
        printf '\n%s\n' '------------------------------------------------------------------------'
        printf '%s %s -- %s\n' "$package" "$version" "$licence"
        printf '%s\n\n' '------------------------------------------------------------------------'
        printf '[LICENSE]\n\n'
        cat "$dir/LICENSE"
        printf '\n'
    } >>"$out"
    ui_count=$((ui_count + 1))
done <<EOF_UI
$ui_packages
EOF_UI

external=$(grep -c . "$tmp_dir/deps.txt")
printf 'collect-notices: %d crates (%d workspace, %d third-party) and %d UI packages -> %s\n' \
    "$external" "$ours" "$((external - ours))" "$ui_count" "$out"
