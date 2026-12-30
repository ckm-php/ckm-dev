#!/bin/sh
# check-deb.sh <path/to/package.deb>
#
# The packaging contract for the CK Dev Linux deb (D29, D33), checked after
# every build (CI's desktop-build.yml, and locally after
# `pnpm tauri build --bundles deb`):
#
#   identity    Package ck-dev, a clean semver Version, amd64, and a file name
#               that carries that version,
#   depends     exactly the pinned runtime set (the tray adds
#               libayatana-appindicator3-1; Node 26 needs libatomic1, which
#               its runtime archive does not bundle),
#   binaries    exactly ck-desktop (the app) in usr/bin, executable; the
#               development CLI is never shipped (D48),
#   contents    the desktop entry, the icons at 32, 128, 256 and 512, the
#               AppStream metainfo and the third-party notices at
#               /usr/share/doc/ck-dev/copyright, and nothing else,
#   scripts     exactly the prerm and postrm maintainer scripts; prerm runs
#               the app's own cleanup helper on remove,
#   notices     the project licence, the crates, Inter (OFL-1.1) and lucide
#               (ISC),
#   never-ship  ck-test-service must not appear anywhere in the package.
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

# libatomic1: Node 26's binary links libatomic.so.1 from the host.
expected_depends='
libatomic1
libayatana-appindicator3-1
libcairo2
libdbus-1-3
libgdk-pixbuf-2.0-0
libglib2.0-0
libgtk-3-0
libnss3-tools
libsoup-3.0-0
libwebkit2gtk-4.1-0
'

metainfo='usr/share/metainfo/dev.ck.desktop.metainfo.xml'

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

# tauri-bundler appends its own defaults to the configured list (the WebKit and
# GTK packages, and the appindicator library it finds when the tray is on), so
# duplicates are possible and tolerated; the *set* must match the pin exactly.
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
raw_listing=$(dpkg-deb -c "$deb")
listing=$(printf '%s\n' "$raw_listing" | extract_paths)
files=$(printf '%s\n' "$raw_listing" | grep -v '^d' | extract_paths)

# Exactly the one program, the app (D48). Nothing else may live in usr/bin:
# not the development CLI, and never the test service.
binaries=$(printf '%s\n' "$files" | grep '^usr/bin/' | LC_ALL=C sort) || true
[ "$binaries" = 'usr/bin/ck-desktop' ] ||
    fail "usr/bin must hold exactly ck-desktop, found:
$(printf '%s\n' "$binaries" | sed 's/^/  /')"

# A regular file, mode 0755 (the deb's files keep the mode tauri gives
# them; a lost executable bit would ship an app that cannot run).
mode=$(printf '%s\n' "$raw_listing" |
    awk -v want='usr/bin/ck-desktop' '{ perms = $1; $1=$2=$3=$4=$5=""; sub(/^[ \t]+/, ""); sub(/^\.\//, ""); if ($0 == want) print perms }')
[ "$mode" = "-rwxr-xr-x" ] || fail "usr/bin/ck-desktop has mode '$mode', expected -rwxr-xr-x"

printf '%s\n' "$listing" | grep -q 'ck-test-service' &&
    fail "ck-test-service must never ship"

printf '%s\n' "$files" | grep -qx 'usr/share/doc/ck-dev/copyright' ||
    fail "missing /usr/share/doc/ck-dev/copyright"

printf '%s\n' "$files" | grep -qx "$metainfo" ||
    fail "missing /$metainfo"

desktop_count=$(printf '%s\n' "$files" | grep -c '^usr/share/applications/.*\.desktop$') || true
[ "$desktop_count" -eq 1 ] || fail "expected one .desktop file, found $desktop_count"

for size in 32x32 128x128 256x256 512x512; do
    printf '%s\n' "$files" | grep -qx "usr/share/icons/hicolor/${size}/apps/ck-desktop.png" ||
        fail "missing hicolor/${size}/apps/ck-desktop.png"
done

# The whole package: nothing may appear outside the expected paths, so an
# accidental extra never rides along unnoticed.
strays=$(printf '%s\n' "$files" |
    grep -v '^usr/bin/ck-desktop$' |
    grep -v '^usr/share/applications/[^/]*\.desktop$' |
    grep -Ev '^usr/share/icons/hicolor/(32x32|128x128|256x256|512x512)/apps/ck-desktop\.png$' |
    grep -v "^${metainfo}\$" |
    grep -v '^usr/share/doc/ck-dev/copyright$') || true
[ -z "$strays" ] || fail "unexpected files in the package:
$(printf '%s\n' "$strays" | sed 's/^/  /')"

tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/ck_check_deb.XXXXXX") || fail "cannot create a temporary folder"
trap 'rm -rf "$tmp_dir"' EXIT INT TERM
mkdir "$tmp_dir/root" "$tmp_dir/control"

dpkg-deb -x "$deb" "$tmp_dir/root"
dpkg-deb -e "$deb" "$tmp_dir/control"

# Nowhere means nowhere: not as a name (above) and not inside any file.
if grep -rlF 'ck-test-service' "$tmp_dir/root" "$tmp_dir/control" >/dev/null 2>&1; then
    fail "ck-test-service appears inside the package:
$(grep -rlF 'ck-test-service' "$tmp_dir/root" "$tmp_dir/control" | sed "s#^$tmp_dir/##;s/^/  /")"
fi

# ---- maintainer scripts -------------------------------------------------------

# Exactly control, md5sums, prerm and postrm: the cleanup at removal (D33) and
# nothing that runs at install time.
control_files=$(cd "$tmp_dir/control" && find . -mindepth 1 -print | sed 's#^\./##' | LC_ALL=C sort)
[ "$control_files" = "$(printf 'control\nmd5sums\npostrm\nprerm')" ] ||
    fail "the control archive must hold exactly control, md5sums, postrm and prerm, found:
$(printf '%s\n' "$control_files" | sed 's/^/  /')"
for script in prerm postrm; do
    [ -x "$tmp_dir/control/$script" ] || fail "the $script script is not executable"
done
# The prerm hands the root cleanup to the app's own helper; never a shell edit
# of /etc/hosts.
grep -qF 'ck-desktop pkg-prerm' "$tmp_dir/control/prerm" ||
    fail "the prerm script does not run 'ck-desktop pkg-prerm'"

# ---- desktop entry ----------------------------------------------------------

# tauri writes the entry from build/deb/ck-dev.desktop.hbs; pin its
# user-facing lines so a config change cannot quietly rename the menu item or
# break dock grouping.
desktop_path=$(printf '%s\n' "$files" | grep '^usr/share/applications/.*\.desktop$')
desktop_file="$tmp_dir/root/$desktop_path"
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
grep -q '^Keywords=.*;$' "$desktop_file" || fail "the desktop entry has no Keywords line"

# ---- metainfo ---------------------------------------------------------------

# Software centres join the metainfo to the desktop entry by its file name.
metainfo_file="$tmp_dir/root/$metainfo"
grep -qF '<id>dev.ck.desktop</id>' "$metainfo_file" || fail "the metainfo id is not dev.ck.desktop"
grep -qF '<project_license>MIT</project_license>' "$metainfo_file" ||
    fail "the metainfo does not name the MIT licence"
grep -qF "<launchable type=\"desktop-id\">$(basename "$desktop_path")</launchable>" "$metainfo_file" ||
    fail "the metainfo's launchable is not $(basename "$desktop_path")"

# ---- notices -----------------------------------------------------------------

copyright="$tmp_dir/root/usr/share/doc/ck-dev/copyright"
[ -s "$copyright" ] || fail "the copyright file is empty"

grep -q 'MIT License' "$copyright" || fail "the copyright file has no project licence"
grep -q '^ring 0\.' "$copyright" || fail "the notices do not name ring"
grep -q '^ed25519-dalek' "$copyright" || fail "the notices do not name ed25519-dalek"
grep -q '^tauri ' "$copyright" || fail "the notices do not name tauri (the app's crates)"
grep -q '^@fontsource-variable/inter .* -- OFL-1\.1$' "$copyright" || fail "the notices do not name Inter"
grep -qF 'SIL OPEN FONT LICENSE Version 1.1' "$copyright" || fail "the notices lack the OFL-1.1 text"
grep -q '^lucide-react .* -- ISC$' "$copyright" || fail "the notices do not name lucide"
grep -qF 'Lucide Icons and Contributors' "$copyright" || fail "the notices lack lucide's licence text"

# A truncated collection would still pass the spot checks above; a floor on
# the size catches a broken collector run that wrote almost nothing.
size=$(wc -c <"$copyright" | tr -d ' ')
[ "$size" -gt 100000 ] || fail "the copyright file is only ${size} bytes; the collection looks truncated"

printf 'check-deb: %s is a valid ck-dev %s package\n' "$(basename "$deb")" "$version"
