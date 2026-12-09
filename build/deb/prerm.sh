#!/bin/sh
# The deb's prerm (D33). On removal only, the app's own helper stops every
# user's engine (SIGTERM, never a kill, one bounded wait), takes CK Dev's
# marked block out of /etc/hosts and removes the system CA. It takes no
# arguments and no input. An upgrade keeps the engine running, and a
# failed or missing helper never fails the removal.
set -u

case "${1:-}" in
    remove)
        /usr/bin/ck-desktop pkg-prerm || true
        ;;
esac

exit 0
