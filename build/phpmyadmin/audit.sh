#!/usr/bin/env bash
# Audits the phpMyAdmin runtime tree statically (nothing is run): only
# folders and regular files (upstream ships no links), no executable bits,
# no ELF binary, no setup/ or examples/ folder, our vendor_config.php in
# place, and a file count in the range a phpMyAdmin release has.
set -euo pipefail

[[ $# == 1 ]] || { echo 'usage: audit.sh <phpMyAdmin runtime folder>' >&2; exit 2; }
tree=$1
[[ -d $tree && ! -L $tree ]] || { echo "audit: not a folder: $tree" >&2; exit 1; }
audit_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
readonly MIN_FILES=1000 MAX_FILES=20000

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
for gone in setup examples; do
  [[ ! -e $tree/$gone ]] || fail "$gone/ is still there" ""
done
cmp -s "$audit_dir/vendor_config.php" "$tree/libraries/vendor_config.php" ||
  fail "libraries/vendor_config.php is not CK Dev's copy" ""
for license in LICENSE CHANGES; do
  [[ -f $tree/licenses/phpmyadmin/$license ]] || fail "licenses/phpmyadmin/$license is missing" ""
done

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
