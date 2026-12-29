# shellcheck shell=bash
# The rules for build/php/patches/<line>/ that the build (php.sh) and the
# pin refresh (refresh-pins.sh) share, so both check a line's patches the
# same way. Source it after lib/fetch.sh. See build/php/patches/README.md.
#
# - 0000-security.patch: the line's Remi backports, there exactly when the
#   lock pins php-patches, with that pin's patch SHA256.
# - 0001-<id>.patch: one pinned AlmaLinux fix (php-backport), there exactly
#   when the lock pins it, with that pin's SHA256.
# - Build fixes from 0100- on, applied after both.

if [ -n "${CK_PATCHES_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_FETCH_SH_LOADED:-}" ]; then
  echo "ck-build: error: source lib/fetch.sh before lib/patches.sh" >&2
  exit 1
fi
CK_PATCHES_SH_LOADED=1

# The security patch's name; only `refresh-pins.sh php-patches` writes it,
# together with the pin.
readonly CK_PHP_SECURITY_PATCH=0000-security.patch
# The name prefix of a pinned backport, `0001-<id>.patch`; only
# `refresh-pins.sh php-backport` writes one, together with the pin.
readonly CK_PHP_BACKPORT_PREFIX=0001-

# ck_php_patch_paths <patch>: prints each path a unified diff's `---` and
# `+++` headers name, without its a/ or b/ prefix, sorted and once each;
# never /dev/null. Hunk bodies are skipped by their line counts, so a removed
# line that starts with `-- ` is not read as a header. Dies on a hunk body it
# cannot read, and on a git header that changes a file outside the hunks.
ck_php_patch_paths() {
  local patch=$1 out
  if [ -L "$patch" ] || [ ! -f "$patch" ]; then
    ck_die "php: not a regular file: $patch"
  fi
  out=$(LC_ALL=C awk '
    function size(range, part) { return split(range, part, ",") == 2 ? part[2] + 0 : 1 }
    o > 0 || n > 0 {
      c = substr($0, 1, 1)
      if (c == " " || c == "") { o--; n-- }
      else if (c == "-") o--
      else if (c == "+") n--
      else if (c != "\\") { bad = 1; exit }
      next
    }
    # Git headers patch applies without a ---/+++ pair: a rename or copy, a
    # mode change, a symlink, a binary change. The path list would miss them.
    /^(rename|copy) (from|to) |^(old|new) mode |^(new|deleted) file mode 120000|^GIT binary patch|^Binary files / { bad = 1; exit }
    /^@@ -[0-9]+(,[0-9]+)? \+[0-9]+(,[0-9]+)? @@/ {
      split($0, field, " ")
      o = size(substr(field[2], 2))
      n = size(substr(field[3], 2))
      next
    }
    /^(---|\+\+\+) / {
      path = substr($0, 5)
      sub(/\t.*$/, "", path)
      if (path == "/dev/null") next
      sub(/^[ab]\//, "", path)
      print path
    }
    END { if (bad || o > 0 || n > 0) exit 1 }
  ' "$patch") || ck_die "php: $patch is not a unified diff this build can read"
  [ -z "$out" ] || printf '%s\n' "$out" | LC_ALL=C sort -u
}

# ck_php_security_patch_check <dir> <commit|none> <sha256|none>: dies unless
# the security patch in <dir> is there exactly when the line's php-patches
# pin is, with the SHA256 that pin records: the refresh writes both, so one
# without the other, or other bytes, is a half-done refresh or a change the
# owner never reviewed.
ck_php_security_patch_check() {
  local dir=$1 commit=$2 want=$3 patch="$1/$CK_PHP_SECURITY_PATCH" got
  if [ "$commit" = none ]; then
    if [ -e "$patch" ] || [ -L "$patch" ]; then
      ck_die "php: $patch is there, but the lock has no php-patches pin for the line; run refresh-pins.sh php-patches again"
    fi
    return 0
  fi
  if [ -L "$patch" ] || [ ! -f "$patch" ] || [ ! -s "$patch" ]; then
    ck_die "php: the lock pins php-patches at $commit, but $patch is missing or empty; run refresh-pins.sh php-patches again"
  fi
  [[ $want =~ ^[0-9a-f]{64}$ ]] || ck_die "php: the lock pins php-patches at $commit with no patch SHA256"
  got=$(ck_sha256 "$patch") || exit 1
  [ "$got" = "$want" ] ||
    ck_die "php: $patch has SHA256 $got, but the lock's php-patches pin records $want; run refresh-pins.sh php-patches again"
}

# ck_php_backport_pin <pins> <id>: prints the SHA256 the pins give the id,
# or nothing. <pins> is `<id> <sha256>` lines, as `lock line` prints them.
ck_php_backport_pin() {
  local id sha
  while read -r id sha; do
    if [ -n "$id" ] && [ "$id" = "$2" ]; then
      printf '%s\n' "$sha"
      return 0
    fi
  done <<<"$1"
}

# ck_php_patch_name_check <file>: dies unless the patch's name is one the
# build knows: the security patch, a pinned backport (0001-<id>.patch, which
# ck_php_backports_check binds to its pin) or a build fix (0100- to 0999-).
# Any other name would apply unpinned, in an order nobody chose.
ck_php_patch_name_check() {
  local name=${1##*/}
  case "$name" in
    "$CK_PHP_SECURITY_PATCH" | "$CK_PHP_BACKPORT_PREFIX"*.patch | 0[1-9][0-9][0-9]-?*.patch) ;;
    *) ck_die "php: $1 has a name the build does not apply: use 0000-security.patch (refresh-pins.sh php-patches), 0001-<id>.patch (refresh-pins.sh php-backport) or 0100- to 0999- for a build fix" ;;
  esac
}

# ck_php_backports_check <dir> <pins>: dies unless the 0001-*.patch files in
# <dir> are exactly the pinned backports, each a regular file with the
# SHA256 its pin records. <pins> is `<id> <sha256>` lines. Like the security
# patch, a file without its pin, a pin without its file, or other bytes is a
# half-done refresh or a change the owner never reviewed.
ck_php_backports_check() {
  local dir=$1 pins=$2 file name id want got sha
  for file in "$dir/$CK_PHP_BACKPORT_PREFIX"*.patch; do
    if [ ! -e "$file" ] && [ ! -L "$file" ]; then continue; fi
    if [ -L "$file" ] || [ ! -f "$file" ]; then
      ck_die "php: not a regular file: $file"
    fi
    name=${file##*/}
    id=${name#"$CK_PHP_BACKPORT_PREFIX"}
    id=${id%.patch}
    want=$(ck_php_backport_pin "$pins" "$id")
    [ -n "$want" ] ||
      ck_die "php: $file is there, but the lock has no php-backport pin for $id; run refresh-pins.sh php-backport, or remove the file (build fixes start at 0100-)"
  done
  while read -r id sha; do
    [ -n "$id" ] || continue
    file="$dir/$CK_PHP_BACKPORT_PREFIX$id.patch"
    if [ -L "$file" ] || [ ! -f "$file" ]; then
      ck_die "php: the lock pins the php-backport $id, but $file is missing or not a regular file; run refresh-pins.sh php-backport again"
    fi
    got=$(ck_sha256 "$file") || exit 1
    [ "$got" = "$sha" ] ||
      ck_die "php: $file has SHA256 $got, but the lock's php-backport pin records $sha; run refresh-pins.sh php-backport again"
  done <<<"$pins"
}
