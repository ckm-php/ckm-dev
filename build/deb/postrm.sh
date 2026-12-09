#!/bin/sh
# The deb's postrm (D33): a fallback for the system CA only, in case the
# prerm helper could not run. It works on fixed names alone: CK Dev's
# reserved certificate file, the links in /etc/ssl/certs whose target is
# exactly that file (the name link ck-dev-ca.pem) or exactly that name link
# (the rehash link <hash>.0, bare or absolute, even when the name link is
# already gone), then the bundle refresh. A name link that points at another
# file is not ours, and neither are its hash links. It never touches /etc/hosts
# (only the app's own helper writes it, D30). Nothing happens on an upgrade,
# a second run removes nothing more, and it always exits 0.
set -u

installed=/usr/local/share/ca-certificates/ck-dev-ca.crt
links=/etc/ssl/certs
name=ck-dev-ca.pem

# The refresh runs every time, even when the prerm helper already removed
# the file: its own refresh may have failed, leaving the CA in the bundle.
remove_ca() {
    if [ -d "$links" ]; then
        # Decided before any link goes: the glob visits <hash>.0 first.
        name_ours=yes
        if [ -L "$links/$name" ]; then
            [ "$(readlink "$links/$name")" = "$installed" ] || name_ours=no
        elif [ -e "$links/$name" ]; then
            name_ours=no
        fi
        for link in "$links"/*; do
            [ -L "$link" ] || continue
            target=$(readlink "$link")
            if [ "$target" = "$installed" ]; then
                rm -f "$link"
            elif [ "$name_ours" = yes ]; then
                case "$target" in
                    "$name" | "$links/$name") rm -f "$link" ;;
                esac
            fi
        done
    fi
    if [ -e "$installed" ] || [ -L "$installed" ]; then
        rm -f "$installed"
    fi
    if command -v update-ca-certificates >/dev/null 2>&1; then
        update-ca-certificates || true
    fi
}

case "${1:-}" in
    remove | purge)
        remove_ca || true
        ;;
esac

exit 0
