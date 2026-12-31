#!/usr/bin/env bash
# Audits the Adminer runtime tree statically (nothing is run): only folders
# and regular files, no executable bits, no ELF binary; at the top exactly
# our index.php entry, adminer/, plugins/ and licenses/; the only PHP outside
# adminer/ is that entry and the Redis driver plugin; adminer/ holds only
# PHP, CSS, JavaScript and SVG files and none of upstream's development
# helpers; and a file count in the range an Adminer release has.
set -euo pipefail

[[ $# == 1 ]] || { echo 'usage: audit.sh <Adminer runtime folder>' >&2; exit 2; }
tree=$1
[[ -d $tree && ! -L $tree ]] || { echo "audit: not a folder: $tree" >&2; exit 1; }
audit_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
readonly MIN_FILES=100 MAX_FILES=400

status=0
# fail <what> <paths>: names up to five of the paths.
fail() {
  local first
  first=$(head -n 5 <<<"$2")
  echo "audit: $1${first:+: ${first//$'\n'/, }}" >&2
  status=1
}

others=$(find "$tree" ! -type d ! -type f -print)
[[ -z $others ]] || fail "not a folder or regular file" "$others"
executables=$(find "$tree" -type f -perm /0111 -print)
[[ -z $executables ]] || fail "executable file" "$executables"
special=$(find "$tree" -perm /6000 -print)
[[ -z $special ]] || fail "setuid or setgid entry" "$special"

top=$(find "$tree" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort | tr '\n' ' ')
[[ $top == 'adminer index.php licenses plugins ' ]] || fail "unexpected top-level entries: $top" ""
cmp -s "$audit_dir/index.php" "$tree/index.php" || fail "index.php is not CK Dev's entry" ""
outside=$(find "$tree" -path "$tree/adminer" -prune -o -type f -print | LC_ALL=C sort)
expected=$(printf '%s\n' "$tree/index.php" "$tree/licenses/adminer/CHANGES" "$tree/licenses/adminer/LICENSE" \
  "$tree/plugins/drivers/redis.php" | LC_ALL=C sort)
[[ $outside == "$expected" ]] || fail "files outside adminer/ are not exactly the entry, the Redis driver and the licence" "$outside"

for required in index.php include/bootstrap.inc.php include/version.inc.php drivers/pgsql.inc.php \
  static/default.css static/functions.js; do
  [[ -f $tree/adminer/$required ]] || fail "adminer/$required is missing" ""
done
for gone in designs.php lang/README.md; do
  [[ ! -e $tree/adminer/$gone ]] || fail "adminer/$gone is still there" ""
done
strays=$(find "$tree/adminer" -type f ! -name '*.php' ! -name '*.css' ! -name '*.js' ! -name '*.svg' -print)
[[ -z $strays ]] || fail "not PHP, CSS, JavaScript or SVG in adminer/" "$strays"

count=$(find "$tree" -type f -print | wc -l)
((count >= MIN_FILES && count <= MAX_FILES)) || fail "$count files, expected $MIN_FILES to $MAX_FILES" ""

# The ELF magic, read from each file's first four bytes.
elves=$(find "$tree" -type f -size +3c -exec sh -c '
  for f; do
    [ "$(head -c 4 "$f" | od -An -tx1 | tr -d " \n")" = 7f454c46 ] && printf "%s\n" "$f"
  done
  exit 0
' sh {} +)
[[ -z $elves ]] || fail "ELF binary" "$elves"
exit "$status"
