#!/usr/bin/env bash
# Static audit: composer.phar is a PHP archive (shebang and `__HALT_COMPILER();`).
set -euo pipefail

[[ $# == 1 ]] || { echo 'usage: audit.sh <composer.phar>' >&2; exit 2; }
phar=$1
[[ -f $phar && ! -L $phar ]] || { echo "audit: not a regular file: $phar" >&2; exit 1; }

status=0
first=$(head -n 1 -- "$phar" | LC_ALL=C tr -d '\0')
[[ $first == '#!/usr/bin/env php' ]] || {
  echo 'audit: composer.phar does not start with #!/usr/bin/env php' >&2
  status=1
}
LC_ALL=C grep -qaF '__HALT_COMPILER();' -- "$phar" || {
  echo 'audit: composer.phar has no __HALT_COMPILER(); stub' >&2
  status=1
}
exit "$status"
