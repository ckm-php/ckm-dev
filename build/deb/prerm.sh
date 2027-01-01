#!/bin/sh
# The deb's prerm (D33): on removal the app's helper stops engines gracefully, removes the hosts
# block and CA. Upgrades keep the engine; a failed helper never fails removal.
set -u

case "${1:-}" in
    remove)
        /usr/bin/ck-desktop pkg-prerm || true
        ;;
esac

exit 0
