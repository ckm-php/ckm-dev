#!/bin/sh
# check-deb.sh <path/to/package.deb>
#
# The packaging contract for the CK Dev Linux deb, checked after every build
# (CI's desktop-build.yml, and locally after `pnpm tauri build --bundles deb`):
#
#   identity   Package ck-dev, a clean semver Version, amd64, and a file name
#              that carries that version,
#   depends    exactly the pinned runtime set, nothing added by hand-waving,
#   contents   one binary (ck-desktop), the desktop entry, the icons and the
#              third-party notices at /usr/share/doc/ck-dev/copyright,
#   never-ship ck-test-service must not appear anywhere in the package.
#
# Fails closed: any drift from the contract is an error, because a package
# that stops matching its own rules should not leave the build machine.
set -eu

fail() {
    printf 'check-deb: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || fail "usage: check-deb.sh <path/to/package.deb>"
deb=$1
[ -f "$deb" ] || fail "no such deb: $deb"

command -v dpkg-deb >/dev/null 2>&1 || fail "dpkg-deb is required"

expected_depends='
libcairo2
libcrypto3
libdbus-1-3
libgdk-pixbuf-2.0-0
libglib2.0-0
libgtk-3-0
libssl3
libsoup-3.0-0
libwebkit2gtk-4.1-0
'

# ---- identity ---------------------------------------------------------------

package=$(dpkg-deb -f "$deb" Package)
version=$(dpkg-deb -f "$deb" Version)
arch=$(dpkg-deb -f "$deb" Architecture)

[ "$package" = "ck-dev" ] || fail "Package is '$package', expected 'ck-dev'"
[ "$arch" = "amd64" ] || fail "Architecture is '$arch', expected 'amd64'"
case "$version" in
    '' | *[!0-9.]*) fail "Version '$version' is not a plain x.y.z semver" ;;
esac
[ "$(printf '%s' "$version" | tr -cd '.' | wc -c | tr -d ' ')" -eq 2 ] ||
    fail "Version '$version' is not a plain x.y.z semver"
case "$version" in
    .* | *. | *..*) fail "Version '$version' is not a plain x.y.z semver" ;;
esac
case "$(basename "$deb")" in
    *"${version}"_amd64.deb) ;;
    *) fail "file name '$(basename "$deb")' does not carry version ${version}" ;;
esac

# ---- depends ----------------------------------------------------------------

# tauri-bundler appends its own defaults to the configured list, so duplicates
# are possible and tolerated; the *set* must match the pin exactly.
actual_depends=$(dpkg-deb -f "$deb" Depends | tr ',' '\n' | sed 's/^ *//;s/ *$//' | sort -u)
if [ "$actual_depends" != "$(printf '%s' "$expected_depends" | sed '/^$/d' | sort -u)" ]; then
    fail "Depends drifted:
$(printf '%s' "$actual_depends" | sed 's/^/  actual:   /')
$(printf '%s' "$expected_depends" | sed '/^$/d' | sed 's/^/  expected: /')"
fi

# ---- contents ----------------------------------------------------------------

# dpkg-deb -c prints: perms owner size date time path. Rebuild the path from
# field 6 on, because file names may contain spaces, and drop a leading ./
# if this dpkg version prints one. Directories (perms starting with d) are
# kept out of the file listing; they carry no contract of their own.
extract_paths() {
    awk '{ $1=$2=$3=$4=$5=""; sub(/^[ \t]+/, ""); print }' | sed 's#^\./##'
}
listing=$(dpkg-deb -c "$deb" | extract_paths)
files=$(dpkg-deb -c "$deb" | grep -v '^d' | extract_paths)

printf '%s\n' "$files" | grep -qx 'usr/bin/ck-desktop' ||
    fail "missing /usr/bin/ck-desktop"

# Exactly one executable: the app. Nothing else may live in usr/bin — the
# package ships only the app itself (D5), and never the test service.
binaries=$(printf '%s\n' "$files" | grep '^usr/bin/') || true
[ "$(printf '%s\n' "$binaries" | grep -c .)" -eq 1 ] ||
    fail "usr/bin must hold exactly one file, found:
$(printf '%s\n' "$binaries" | sed 's/^/  /')"

printf '%s\n' "$listing" | grep -q 'ck-test-service' &&
    fail "ck-test-service must never ship"

printf '%s\n' "$files" | grep -qx 'usr/share/doc/ck-dev/copyright' ||
    fail "missing /usr/share/doc/ck-dev/copyright"

desktop_count=$(printf '%s\n' "$files" | grep -c '^usr/share/applications/.*\.desktop$') || true
[ "$desktop_count" -eq 1 ] || fail "expected one .desktop file, found $desktop_count"

for size in 32x32 128x128; do
    printf '%s\n' "$files" | grep -qx "usr/share/icons/hicolor/${size}/apps/ck-desktop.png" ||
        fail "missing hicolor/${size}/apps/ck-desktop.png"
done

# The whole package: nothing may appear outside the expected folders, so an
# accidental extra never rides along unnoticed.
strays=$(printf '%s\n' "$files" |
    grep -v '^usr/bin/ck-desktop$' |
    grep -v '^usr/share/applications/' |
    grep -v '^usr/share/icons/hicolor/' |
    grep -v '^usr/share/doc/ck-dev/copyright$') || true
[ -z "$strays" ] || fail "unexpected files in the package:
$(printf '%s\n' "$strays" | sed 's/^/  /')"

# ---- notices -----------------------------------------------------------------

tmp_dir=${TMPDIR:-/tmp}/ck_check_deb_$$
mkdir -p "$tmp_dir"
trap 'rm -rf "$tmp_dir"' EXIT INT TERM

dpkg-deb -x "$deb" "$tmp_dir"
copyright="$tmp_dir/usr/share/doc/ck-dev/copyright"
[ -s "$copyright" ] || fail "the copyright file is empty"

# ---- desktop entry ----------------------------------------------------------

# tauri writes the entry from the config; pin its user-facing lines so a config
# change cannot quietly rename the menu item or break dock grouping.
desktop_path=$(printf '%s\n' "$files" | grep '^usr/share/applications/.*\.desktop$')
desktop_file="$tmp_dir/$desktop_path"
[ -f "$desktop_file" ] || fail "cannot extract the desktop entry"
for line in \
    'Type=Application' \
    'Name=CK Dev' \
    'Exec=ck-desktop' \
    'Icon=ck-desktop' \
    'StartupWMClass=ck-desktop' \
    'Terminal=false' \
    'Categories=Development;'; do
    grep -qxF "$line" "$desktop_file" ||
        fail "the desktop entry lacks '$line'"
done

grep -q 'MIT License' "$copyright" || fail "the copyright file has no project licence"
grep -q '^ring 0\.' "$copyright" || fail "the notices do not name ring"
grep -q '^ed25519-dalek' "$copyright" || fail "the notices do not name ed25519-dalek"

# A truncated collection would still pass the two spot checks above; a floor
# on the size catches a broken collector run that wrote almost nothing.
size=$(wc -c <"$copyright" | tr -d ' ')
[ "$size" -gt 100000 ] || fail "the copyright file is only ${size} bytes; the collection looks truncated"

printf 'check-deb: %s is a valid ck-dev %s package\n' "$(basename "$deb")" "$version"
