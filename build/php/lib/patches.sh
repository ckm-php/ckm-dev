# shellcheck shell=bash
# Rules for build/php/patches/<line>/, shared by php.sh and refresh-pins.sh (patches/README.md):
# 0000-security.patch with the php-patches pin, 0001-<id>.patch per php-backport pin, build
# fixes from 0100-.

if [ -n "${CK_PATCHES_SH_LOADED:-}" ]; then
  return 0
fi
if [ -z "${CK_FETCH_SH_LOADED:-}" ]; then
  echo "ck-build: error: source lib/fetch.sh before lib/patches.sh" >&2
  exit 1
fi
CK_PATCHES_SH_LOADED=1

readonly CK_PHP_SECURITY_PATCH=0000-security.patch
readonly CK_PHP_BACKPORT_PREFIX=0001-

# Prints the paths a diff's headers name; hunks are skipped by line count, so a removed `-- `
# line is not read as a header.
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

# The security patch exists exactly when pinned, with the pinned SHA256.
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

# Prints the SHA256 pinned for an id; pins are `<id> <sha256>` lines.
ck_php_backport_pin() {
  local id sha
  while read -r id sha; do
    if [ -n "$id" ] && [ "$id" = "$2" ]; then
      printf '%s\n' "$sha"
      return 0
    fi
  done <<<"$1"
}

# Only known patch names; others would apply unpinned.
ck_php_patch_name_check() {
  local name=${1##*/}
  case "$name" in
    "$CK_PHP_SECURITY_PATCH" | "$CK_PHP_BACKPORT_PREFIX"*.patch | 0[1-9][0-9][0-9]-?*.patch) ;;
    *) ck_die "php: $1 has a name the build does not apply: use 0000-security.patch (refresh-pins.sh php-patches), 0001-<id>.patch (refresh-pins.sh php-backport) or 0100- to 0999- for a build fix" ;;
  esac
}

# The 0001-*.patch files are exactly the pinned backports.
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
