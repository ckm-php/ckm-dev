#!/usr/bin/env bash
# install-test.sh <container|runner> <path/to/ck-dev_<version>_amd64.deb>
#
# The CI install test of the deb (D33): the only automated cover of the root
# path that runs at `apt remove`. It installs and removes packages and edits
# /etc/hosts and the system trust store as root, so it refuses to run outside
# GitHub Actions, where both places are throwaway. Never run it on a machine
# you keep.
#
# It has two parts, because a container's /etc/hosts is a bind mount that the
# helper's atomic rename cannot replace:
#
#   container  In a clean ubuntu:24.04 container (`docker run --init`): the
#              deb installs with apt alone (Depends resolves on a minimal
#              system); `ck --version` and `ck paths` run; a throwaway
#              certificate is planted under the CA's reserved name with the
#              links update-ca-certificates makes; a test user starts a
#              supervisor through `ck`. After `apt-get remove`: the
#              supervisor has exited, the certificate and its links are gone,
#              the package's files are gone and the user's data folder is
#              still there. After `apt-get purge`: nothing of the package is
#              left outside that home. Then the upgrade: the previous
#              published deb (the committed catalog's app entry, or the pinned
#              v0.2.0) is downloaded and checked, installed, the test user's
#              supervisor started, and this deb installed over it exactly as
#              the app's root helper does (a 0600 copy in a 0700 folder under
#              /run, apt-get with the helper's flags and environment). The
#              supervisor must still run; a removal then stops it.
#   runner     On the GitHub-hosted ubuntu-24.04 runner itself: foreign lines
#              around a well-formed marked block in /etc/hosts; after the
#              removal the block is gone and every foreign byte is identical.
#              Then a malformed block (a BEGIN marker with no END), which the
#              removal must leave untouched. /etc/hosts is restored at exit.
#
# The part is named on the command line and must match what the script finds:
# /etc/hosts is a mount point in a container and a plain file on the runner.
set -euo pipefail

say() {
    printf 'install-test: %s\n' "$*"
}

fail() {
    printf 'install-test: FAIL: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 2 ] || fail "usage: install-test.sh <container|runner> <path/to/ck-dev_<version>_amd64.deb>"
part=$1
deb=$2
case "$part" in
    container | runner) ;;
    *) fail "the part must be 'container' or 'runner', not '$part'" ;;
esac

# ---- guards -------------------------------------------------------------------

[ "${GITHUB_ACTIONS:-}" = true ] ||
    fail "this test runs only in GitHub Actions (GITHUB_ACTIONS=true): it installs and removes packages and edits /etc/hosts and the trust store as root"
[ "$(id -u)" -eq 0 ] || fail "this test must run as root"
[ -f "$deb" ] || fail "no such deb: $deb"
case "$(basename "$deb")" in
    ck-dev_*_amd64.deb) ;;
    *) fail "'$(basename "$deb")' is not a ck-dev_<version>_amd64.deb" ;;
esac

hosts_is_mount() {
    awk '$5 == "/etc/hosts" { found = 1 } END { exit !found }' /proc/self/mountinfo
}
if hosts_is_mount; then
    found=container
    say "/etc/hosts is a bind mount: this is a container"
else
    found=runner
    say "/etc/hosts is a plain file: this is not a container"
fi
[ "$found" = "$part" ] ||
    fail "asked for the $part part, but this looks like the $found's environment; refusing"
if [ "$part" = runner ]; then
    [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] ||
        fail "the runner part edits /etc/hosts; it runs only on a GitHub-hosted runner (RUNNER_ENVIRONMENT=github-hosted)"
fi
say "running the $part part"

# ---- shared -------------------------------------------------------------------

export DEBIAN_FRONTEND=noninteractive
package=ck-dev
installed_ca=/usr/local/share/ca-certificates/ck-dev-ca.crt
links_dir=/etc/ssl/certs
begin_marker='# ck-dev sites BEGIN'
end_marker='# ck-dev sites END'

work=$(mktemp -d /tmp/ck-install-test.XXXXXX)
trap 'rm -rf "$work"' EXIT
deb_dir=$(cd "$(dirname "$deb")" && pwd -P)
src_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
# apt reads a local deb as its unprivileged _apt user.
chmod 0755 "$work"
cp "$deb" "$work/"
local_deb="$work/$(basename "$deb")"
chmod 0644 "$local_deb"

apt_get() {
    apt-get -q -y -o Dpkg::Use-Pty=0 "$@"
}

# Runs a command as the container's test user <user>, with a clean
# environment.
as_user() {
    local user=$1
    shift
    runuser -u "$user" -- env -i HOME="/home/$user" PATH=/usr/bin:/bin LANG=C.UTF-8 "$@"
}

install_deb() {
    say "installing $(basename "$local_deb")"
    apt_get install --no-install-recommends "$local_deb"
    dpkg-query -W -f='${Status}\n' "$package" | grep -qx 'install ok installed' ||
        fail "$package is not installed after apt-get install"
}

# The removal must finish on its own: prerm waits at most 60 s for the
# supervisors, and it never fails the removal.
remove_deb() {
    local verb=$1
    say "apt-get $verb $package"
    timeout 180 apt-get -q -y -o Dpkg::Use-Pty=0 "$verb" "$package" ||
        fail "apt-get $verb $package failed or hung (exit $?)"
}

assert_purged() {
    if dpkg-query -W -f='${Status}\n' "$package" >"$work/status" 2>/dev/null; then
        grep -qx 'unknown ok not-installed' "$work/status" ||
            fail "$package is still known to dpkg after the purge: $(cat "$work/status")"
    fi
    if compgen -G "/var/lib/dpkg/info/$package.*" >/dev/null; then
        fail "dpkg still holds $package's control files: $(echo /var/lib/dpkg/info/"$package".*)"
    fi
}

# ---- container part -------------------------------------------------------------

# The test user's supervisor, started through `ck` as the app does. Prints
# its pid.
start_supervisor() {
    local user=$1 home=$2 pid=
    as_user "$user" ck paths >/dev/null
    as_user "$user" ck stop ck-install-test-no-such-service >/dev/null 2>&1 || true
    for _ in $(seq 1 60); do
        pid=$(as_user "$user" ck status --json 2>/dev/null | jq -r '.supervisor.pid // empty') || pid=
        [ -n "$pid" ] && break
        sleep 0.5
    done
    [ -n "$pid" ] || fail "no supervisor answered for $user; its log:
$(cat "$home/.local/share/ck-dev/logs/supervisor.log" 2>/dev/null || true)"
    printf '%s\n' "$pid"
}

# Waits up to 5 s for <pid> to stop running (a zombie waiting for the init
# process no longer runs). Prints its last state; empty means gone.
wait_exited() {
    local pid=$1 state=
    for _ in $(seq 1 10); do
        state=$(awk '{ print $3 }' "/proc/$pid/stat" 2>/dev/null) || state=
        { [ -z "$state" ] || [ "$state" = Z ]; } && break
        sleep 0.5
    done
    printf '%s\n' "$state"
}

# The previous published deb: the committed catalog's app entry when it is
# older than this deb, otherwise v0.2.0, the last release that cannot update
# itself (its hash is the one the release recorded). Prints "url sha256
# size", size "-" when unknown, or nothing when no release is older.
previous_release() {
    local version=$1 payload=$src_dir/catalog/payload-v1.json entry
    local fallback_version=0.2.0
    local fallback_sha=475eecfe997b0c2bd60c37cbf594bae6ba253926527df75525f1d0ec68ec1f3a
    if [ -f "$payload" ]; then
        entry=$(jq -r '.app // empty | .version as $version
            | first(.artifacts[] | select(.os == "linux" and .arch == "x86_64" and .kind == "deb"))
            | [$version, .url, .sha256, .size] | map(tostring) | join(" ")' "$payload")
        if [ -n "$entry" ] && dpkg --compare-versions "${entry%% *}" lt "$version"; then
            printf '%s\n' "${entry#* }"
            return
        fi
    fi
    if dpkg --compare-versions "$fallback_version" lt "$version"; then
        printf '%s %s -\n' \
            "https://github.com/ckm-php/ckm-dev/releases/download/v$fallback_version/ck-dev_${fallback_version}_amd64.deb" \
            "$fallback_sha"
    fi
}

upgrade_part() {
    local user=ckupgrade home=/home/ckupgrade version previous url sha size old stage copy pid state status
    version=$(dpkg-deb -f "$local_deb" Version)
    previous=$(previous_release "$version")
    if [ -z "$previous" ]; then
        say "upgrade: no published release is older than $version; skipped"
        return
    fi
    read -r url sha size <<<"$previous"
    say "upgrade: from $url to $version"

    # The download goes into its own empty folder and is used only once its
    # hash (and size, when known) match.
    apt_get install --no-install-recommends curl
    mkdir -m 0755 "$work/previous"
    old="$work/previous/$(basename "$url")"
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$old" "$url" || fail "could not download $url"
    if [ "$size" != - ] && [ "$(stat -c %s "$old")" != "$size" ]; then
        fail "$url is $(stat -c %s "$old") bytes, not $size"
    fi
    [ "$(sha256sum <"$old" | cut -d ' ' -f 1)" = "$sha" ] || fail "$url does not have SHA256 $sha"
    chmod 0644 "$old"
    apt_get install --no-install-recommends "$old"
    dpkg-query -W -f='${Status}\n' "$package" | grep -qx 'install ok installed' ||
        fail "the previous release is not installed"

    # A fresh user, so the data folder is the previous release's own.
    useradd --create-home --shell /bin/bash "$user"
    pid=$(start_supervisor "$user" "$home")
    say "upgrade: supervisor $pid runs as $user on the previous release"

    # The root helper's staging and command, flag for flag.
    stage=$(mktemp -d /run/ck-dev-update.XXXXXXXXXX)
    chmod 0700 "$stage"
    copy="$stage/$(basename "$local_deb")"
    install -m 0600 "$local_deb" "$copy"
    status=0
    env -i PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive LC_ALL=C \
        /usr/bin/apt-get install --yes --no-install-recommends --no-remove -o DPkg::Lock::Timeout=60 "$copy" \
        </dev/null || status=$?
    rm -rf "$stage"
    [ "$status" -eq 0 ] || fail "apt-get with the helper's flags failed (exit $status)"
    [ "$(dpkg-query --show --showformat='${Status}\t${Version}' "$package")" = "install ok installed"$'\t'"$version" ] ||
        fail "after the upgrade dpkg reports: $(dpkg-query --show --showformat='${Status}\t${Version}' "$package")"
    say "upgrade: $package $version is installed"

    # An upgrade keeps the engine running; its program file was replaced, so
    # the kernel may report it as deleted.
    state=$(awk '{ print $3 }' "/proc/$pid/stat" 2>/dev/null) || state=
    { [ -n "$state" ] && [ "$state" != Z ]; } || fail "supervisor $pid stopped during the upgrade"
    [ "$(stat -c %u "/proc/$pid")" = "$(id -u "$user")" ] || fail "process $pid is no longer $user's"
    say "upgrade: supervisor $pid still runs ($(readlink "/proc/$pid/exe"))"

    remove_deb purge
    state=$(wait_exited "$pid")
    [ -z "$state" ] || [ "$state" = Z ] ||
        fail "supervisor $pid of the old program is still running after the removal (state $state)"
    assert_purged
    say "upgrade: the removal stopped it"
}

container_part() {
    local user=cktest home=/home/cktest data pid hash cert_line hosts_before
    data=$home/.local/share/ck-dev
    hosts_before=$work/hosts.before
    cp /etc/hosts "$hosts_before"

    apt_get update
    # The deb alone first: its Depends must resolve on a minimal system.
    install_deb

    say "ck --version and ck paths"
    ck --version
    ck paths

    # Every file and link the package installed (directories are shared).
    dpkg-query -L "$package" | while IFS= read -r path; do
        if [ -L "$path" ] || { [ -e "$path" ] && [ ! -d "$path" ]; }; then
            printf '%s\n' "$path"
        fi
    done >"$work/package-files"
    grep -qx /usr/bin/ck "$work/package-files" || fail "the package did not install /usr/bin/ck"
    grep -qx /usr/bin/ck-desktop "$work/package-files" || fail "the package did not install /usr/bin/ck-desktop"

    # Test tools, only after the Depends proof above.
    apt_get install --no-install-recommends openssl ca-certificates jq

    # A throwaway certificate under the CA's reserved name, registered by the
    # real update-ca-certificates, so its links have their true shape: the
    # name link to the file and the hash link to the name link.
    say "planting a throwaway certificate at $installed_ca"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$work/throwaway.key" -out "$installed_ca" -days 1 \
        -subj '/CN=CK Dev install test (throwaway)' 2>/dev/null
    update-ca-certificates
    hash=$(openssl x509 -hash -noout -in "$installed_ca")
    [ -L "$links_dir/ck-dev-ca.pem" ] || fail "update-ca-certificates made no name link"
    [ "$(readlink "$links_dir/$hash.0")" = ck-dev-ca.pem ] ||
        fail "update-ca-certificates made no hash link $hash.0"
    cert_line=$(sed -n 2p "$installed_ca")
    grep -qF -- "$cert_line" "$links_dir/ca-certificates.crt" ||
        fail "the throwaway certificate is not in the bundle"

    # A test user starts a supervisor the way the app does: `ck` runs
    # /usr/bin/ck supervisor run --detached through client::ensure. The stop of
    # an unknown service fails after the supervisor is up; that is expected.
    useradd --create-home --shell /bin/bash "$user"
    say "starting a supervisor as $user"
    pid=$(start_supervisor "$user" "$home")
    [ "$(readlink "/proc/$pid/exe")" = /usr/bin/ck ] ||
        fail "supervisor $pid does not run /usr/bin/ck ($(readlink "/proc/$pid/exe"))"
    # The arguments after the program, as the removal's matcher reads them.
    [ "$(tr '\0' ' ' <"/proc/$pid/cmdline" | cut -d ' ' -f 2-)" = "supervisor run --detached " ] ||
        fail "supervisor $pid has unexpected arguments: $(tr '\0' ' ' <"/proc/$pid/cmdline")"
    [ "$(stat -c %u "/proc/$pid")" = "$(id -u "$user")" ] || fail "supervisor $pid is not $user's"
    say "supervisor $pid runs as $user"
    [ -d "$data" ] || fail "the data folder $data was not created"

    remove_deb remove

    state=$(wait_exited "$pid")
    { [ -z "$state" ] || [ "$state" = Z ]; } ||
        fail "supervisor $pid is still running after the removal (state $state)"
    say "the supervisor exited"

    # The certificate, its name link and its hash link are gone, and the
    # bundle no longer carries it.
    if [ -e "$installed_ca" ] || [ -L "$installed_ca" ]; then
        fail "$installed_ca is still there"
    fi
    if [ -e "$links_dir/ck-dev-ca.pem" ] || [ -L "$links_dir/ck-dev-ca.pem" ]; then
        fail "the name link $links_dir/ck-dev-ca.pem is still there"
    fi
    if [ -L "$links_dir/$hash.0" ] && [ "$(readlink "$links_dir/$hash.0")" = ck-dev-ca.pem ]; then
        fail "the hash link $links_dir/$hash.0 is still there"
    fi
    leftovers=$(find "$links_dir" -maxdepth 1 -type l -lname '*ck-dev-ca*' -print)
    [ -z "$leftovers" ] || fail "links to the CA are left in $links_dir:
$leftovers"
    if grep -qF -- "$cert_line" "$links_dir/ca-certificates.crt"; then
        fail "the bundle still carries the certificate"
    fi
    say "the certificate and its links are gone"

    # Every file the package installed is gone.
    while IFS= read -r path; do
        if [ -e "$path" ] || [ -L "$path" ]; then
            fail "the package file $path is still there"
        fi
    done <"$work/package-files"
    say "the package's files are gone"

    # The removal never touches a user's data, and here there was no hosts
    # block to take out.
    [ -d "$data" ] || fail "the data folder $data was removed"
    cmp -s "$hosts_before" /etc/hosts || fail "/etc/hosts changed, though it held no ck-dev block"
    say "the user's data folder is kept"

    remove_deb purge
    assert_purged
    [ -d "$data" ] || fail "the purge removed the data folder $data"

    # Nothing of the package is left outside the user's home. apt's cache,
    # this test's own folders and the mounted deb and checkout are not the
    # package's.
    leftovers=$(find / -xdev \
        \( -path /proc -o -path /sys -o -path /dev -o -path "$home" -o -path "$work" \
        -o -path /var/cache/apt -o -path "$deb_dir" -o -path "$src_dir" \) -prune -o \
        \( -iname 'ck-dev*' -o -name 'ck-desktop*' -o -name 'CK Dev*' -o -name 'dev.ck.desktop*' \) \
        -print)
    [ -z "$leftovers" ] || fail "left behind after the purge:
$leftovers"
    [ ! -e /usr/bin/ck ] || fail "/usr/bin/ck is still there"
    say "nothing of the package is left outside $home"

    upgrade_part
}

# ---- runner part ------------------------------------------------------------------

# The block exactly as the app renders it (hosts::render_block).
write_block() {
    printf '%s\n' "$begin_marker"
    printf '%s\n' "# Everything between these markers is CK Dev's and is"
    printf '%s\n' "# replaced on every sync; everything outside them is left alone."
    printf '%s\n' '127.0.0.1 install-test.test'
    printf '%s\n' '127.0.0.1 second-site.test'
    printf '%s\n' "$end_marker"
}

runner_part() {
    local original=$work/hosts.original base=$work/hosts.base
    local before=$work/foreign.before after=$work/foreign.after
    local planted=$work/hosts.planted expected=$work/hosts.expected

    cp /etc/hosts "$original"
    # shellcheck disable=SC2064 # $original is fixed now; restore those bytes
    trap "cat '$original' >/etc/hosts; rm -rf '$work'" EXIT

    # The runner's own lines, ending in a newline, then foreign lines on both
    # sides of the block.
    cp "$original" "$base"
    if [ -s "$base" ] && [ "$(tail -c 1 "$base" | od -An -c | tr -d ' ')" != '\n' ]; then
        printf '\n' >>"$base"
    fi
    printf '%s\n' '# install test: a foreign line before the block' '10.255.0.1 before.install-test.example' >"$before"
    printf '%s\n' '10.255.0.2 after.install-test.example' '# install test: a foreign line after the block' >"$after"

    apt_get update

    say "case 1: a well-formed block between foreign lines"
    install_deb
    { cat "$base" "$before"; write_block; cat "$after"; } >"$planted"
    cat "$base" "$before" "$after" >"$expected"
    cat "$planted" >/etc/hosts
    remove_deb remove
    if ! cmp -s "$expected" /etc/hosts; then
        diff -u "$expected" /etc/hosts >&2 || true
        fail "/etc/hosts is not the foreign lines alone after the removal"
    fi
    say "the block is gone and the foreign lines are byte-identical"
    remove_deb purge
    assert_purged

    say "case 2: a malformed block (BEGIN with no END) is left untouched"
    install_deb
    {
        cat "$base" "$before"
        printf '%s\n' "$begin_marker" '127.0.0.1 install-test.test'
        cat "$after"
    } >"$planted"
    cat "$planted" >/etc/hosts
    remove_deb remove
    if ! cmp -s "$planted" /etc/hosts; then
        diff -u "$planted" /etc/hosts >&2 || true
        fail "the removal changed /etc/hosts although its block is malformed"
    fi
    say "the malformed block is untouched"
    remove_deb purge
    assert_purged
}

case "$part" in
    container) container_part ;;
    runner) runner_part ;;
esac
say "the $part part passed"
