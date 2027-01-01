#!/bin/sh
# postrm (D33): fallback that removes only CK Dev's CA certificate and its links, by fixed names,
# in case prerm could not. Never touches /etc/hosts (D30). Always exits 0.
set -u

installed=/usr/local/share/ca-certificates/ck-dev-ca.crt
links=/etc/ssl/certs
name=ck-dev-ca.pem

# Refresh even if the file is gone: prerm's refresh may have failed.
remove_ca() {
    if [ -d "$links" ]; then
        # Decided before links go: the glob visits <hash>.0 first.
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
