#!/usr/bin/env bash
# No-network tests: real smoke/clean defaults and synthetic policy changes.
# The planner and build/platforms.sh run in temporary copies of the tree, each
# with its own catalog/platforms.json, so the cases hold whichever OSes the
# real switch lists (D37).
TEST_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../lib/common.sh
. "$TEST_DIR/../lib/common.sh"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/ck-matrix-test.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
manifest=$CK_REPO_ROOT/catalog/php-lines.json
# The real lock, plus a `<line>.0` pin for any line that has none yet (a new
# line is in the manifest before its first pin), so the cases below hold
# whether or not every line is pinned. The real tree is planned as it is.
lock=$tmp/sources.lock.json
jq --slurpfile manifest "$manifest" '
  [.entries[] | select(.name == "php") | .version | split(".")[:-1] | join(".")] as $pinned
  | .entries += [$manifest[0].lines[].line | select(. as $line | $pinned | index($line) | not)
      | {name: "php", version: "\(.).0"}]
' "$CK_REPO_ROOT/catalog/sources.lock.json" >"$lock"

# tree <dir> <active OSes as a JSON array>: a copy of what the planner reads,
# with its own switch.
tree() {
  mkdir -p "$1/build/php/lib" "$1/catalog"
  cp "$TEST_DIR/../plan-matrix.sh" "$1/build/php/"
  cp "$TEST_DIR/../lib/common.sh" "$TEST_DIR/../lib/version.sh" "$1/build/php/lib/"
  cp "$CK_REPO_ROOT/build/platforms.sh" "$1/build/"
  cp "$manifest" "$lock" "$1/catalog/"
  printf '{"schema": 1, "active": %s}\n' "$2" >"$1/catalog/platforms.json"
}
tree "$tmp/linux" '["linux"]'
tree "$tmp/both" '["linux", "macos"]'

# The real switch is valid, whatever it lists.
bash "$CK_REPO_ROOT/build/platforms.sh" active >/dev/null
bash "$CK_REPO_ROOT/build/php/plan-matrix.sh" release >/dev/null

# reject <tree> <message> <planner args...>
reject() {
  local root=$1 message=$2
  shift 2
  if bash "$root/build/php/plan-matrix.sh" "$@" >"$tmp/out" 2>"$tmp/err"; then
    ck_die "plan self-test: unexpectedly accepted a selection"
  fi
  if [ -s "$tmp/out" ] || ! grep -qF -- "$message" "$tmp/err"; then
    cat "$tmp/err" >&2
    ck_die "plan self-test: expected refusal: $message"
  fi
}

# platforms <tree> <args...>: build/platforms.sh in that tree.
platforms() {
  local root=$1
  shift
  bash "$root/build/platforms.sh" "$@"
}

# The switch helper's three answers, in the fixed order.
[ "$(platforms "$tmp/linux" active)" = linux ]
[ "$(platforms "$tmp/linux" gate-matrix)" = '["ubuntu-24.04"]' ]
[ "$(platforms "$tmp/linux" runtime php)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" runtime nginx)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" runtime mysql)" = linux-x86_64 ]
tree "$tmp/all" '["windows", "macos", "linux"]'
[ "$(platforms "$tmp/all" active)" = $'linux\nmacos\nwindows' ]
[ "$(platforms "$tmp/all" gate-matrix)" = '["ubuntu-24.04","macos-15","windows-2025"]' ]
[ "$(platforms "$tmp/both" runtime php)" = $'linux-x86_64\nmacos-aarch64' ]
[ "$(platforms "$tmp/both" runtime nginx)" = $'linux-x86_64\nmacos-aarch64' ]
[ "$(platforms "$tmp/both" runtime mysql)" = linux-x86_64 ]
for name in valkey mailpit composer phpmyadmin adminer node postgresql; do
  [ "$(platforms "$tmp/linux" runtime "$name")" = linux-x86_64 ]
  [ "$(platforms "$tmp/both" runtime "$name")" = linux-x86_64 ]
done
# What exists, whatever the switch lists: every OS, its runner, and each
# runtime's built platforms.
[ "$(platforms "$tmp/linux" known)" = "$(platforms "$tmp/all" active)" ]
[ "$(platforms "$tmp/linux" gate-matrix --all)" = "$(platforms "$tmp/all" gate-matrix)" ]
[ "$(platforms "$tmp/linux" known php)" = $'linux-x86_64\nmacos-aarch64' ]
[ "$(platforms "$tmp/linux" known nginx)" = $'linux-x86_64\nmacos-aarch64' ]
[ "$(platforms "$tmp/linux" known mysql)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known valkey)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known mailpit)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known composer)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known phpmyadmin)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known adminer)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known node)" = linux-x86_64 ]
[ "$(platforms "$tmp/linux" known postgresql)" = linux-x86_64 ]
# The PHP lines build no platform the helper does not know for PHP.
[ "$(jq -r '[.lines[].platforms[]] | unique | .[]' "$manifest")" = "$(platforms "$tmp/both" runtime php)" ]
printf 'plan self-test: the switch helper lists active and known OSes, runners and runtime platforms OK\n'

# switch_free <tree>: the subcommands that never read the switch still answer.
switch_free() {
  [ "$(platforms "$1" known)" = "$(platforms "$tmp/all" active)" ] ||
    ck_die "plan self-test: known needed the switch"
  [ "$(platforms "$1" known php)" = $'linux-x86_64\nmacos-aarch64' ] ||
    ck_die "plan self-test: known php needed the switch"
  [ "$(platforms "$1" gate-matrix --all)" = '["ubuntu-24.04","macos-15","windows-2025"]' ] ||
    ck_die "plan self-test: gate-matrix --all needed the switch"
}

# reject_switch <message> <switch file contents>: every subcommand that reads
# the switch, and the planner, refuse it; the others still answer.
reject_switch() {
  local message=$1 args
  printf '%s' "$2" >"$tmp/bad/catalog/platforms.json"
  for args in active gate-matrix 'runtime php'; do
    # shellcheck disable=SC2086 # args holds the subcommand and its argument
    if platforms "$tmp/bad" $args >"$tmp/out" 2>"$tmp/err" || [ -s "$tmp/out" ] ||
      ! grep -qF -- "$message" "$tmp/err"; then
      cat "$tmp/err" >&2
      ck_die "plan self-test: $args accepted a bad switch: $2"
    fi
  done
  reject "$tmp/bad" "$message" push
  switch_free "$tmp/bad"
}
tree "$tmp/bad" '["linux"]'
bad='must be {"schema":1,"active":[...]}'
reject_switch "$bad" ''
reject_switch "$bad" '{"schema": 1, "active": ["linux"]'
reject_switch "$bad" '{"schema": 1, "active": []}'
reject_switch "$bad" '{"schema": 1, "active": ["linux", "freebsd"]}'
reject_switch "$bad" '{"schema": 1, "active": ["Linux"]}'
reject_switch "$bad" '{"schema": 1, "active": ["linux", "linux"]}'
reject_switch "$bad" '{"schema": 2, "active": ["linux"]}'
reject_switch "$bad" '{"schema": 1, "active": "linux"}'
reject_switch "$bad" '{"schema": 1, "active": ["linux"], "paused": ["macos"]}'
reject_switch "$bad" '["linux"]'
reject_switch "$bad" '{"schema": 1, "active": ["linux"]}{"schema": 1, "active": ["macos"]}'
reject_switch "$bad" '{"schema": 1, "active": ["linux"]}
{"schema": 1, "active": ["linux"]}'
rm "$tmp/bad/catalog/platforms.json"
reject "$tmp/bad" 'is missing or not a regular file' push
switch_free "$tmp/bad"
ln -s "$tmp/linux/catalog/platforms.json" "$tmp/bad/catalog/platforms.json"
reject "$tmp/bad" 'is missing or not a regular file' push
switch_free "$tmp/bad"
if platforms "$tmp/linux" runtime python 2>/dev/null; then ck_die "plan self-test: an unknown runtime was accepted"; fi
if platforms "$tmp/linux" known python 2>/dev/null; then ck_die "plan self-test: known took an unknown runtime"; fi
if platforms "$tmp/linux" known php nginx 2>/dev/null; then ck_die "plan self-test: known took two runtimes"; fi
if platforms "$tmp/linux" gate-matrix --bogus 2>/dev/null; then ck_die "plan self-test: gate-matrix took an unknown flag"; fi
if platforms "$tmp/linux" gate-matrix --all extra 2>/dev/null; then ck_die "plan self-test: gate-matrix took an extra argument"; fi
tree "$tmp/macos" '["macos"]'
for name in mysql valkey mailpit composer phpmyadmin adminer node postgresql; do
  if platforms "$tmp/macos" runtime "$name" 2>/dev/null; then
    ck_die "plan self-test: $name had an active platform on macOS"
  fi
done
tree "$tmp/windows" '["windows"]'
if platforms "$tmp/windows" runtime php 2>/dev/null; then ck_die "plan self-test: php had an active platform on Windows"; fi
printf 'plan self-test: a missing, malformed, empty or unknown switch, bad arguments and a runtime with no active platform refused; known and gate-matrix --all need no switch\n'

# Push and PR smoke every configured pair, paused OSes included.
for root in "$tmp/linux" "$tmp/both"; do
  plan=$root/build/php/plan-matrix.sh
  smoke=$(bash "$plan" push)
  [ "$smoke" = "$(bash "$plan" pull_request)" ]
  [ "$smoke" = "$(bash "$plan" workflow_dispatch $'8.5\t7.4\n8.4 8.2\n8.3 8.5 8.1\t8.0' 'macos linux linux' false)" ]
  jq -e '
    (.tool.include == [
      {os: "linux", arch: "x86_64", runner: "ubuntu-24.04"},
      {os: "macos", arch: "aarch64", runner: "macos-15"}
    ])
    and ([.php.include[] | [.os, .line, .stack]] == [
      ["linux", "7.4", "legacy"], ["linux", "8.0", "legacy"],
      ["linux", "8.1", "current"], ["linux", "8.2", "current"],
      ["linux", "8.3", "current"], ["linux", "8.4", "current"],
      ["linux", "8.5", "current"], ["macos", "7.4", "legacy"],
      ["macos", "8.0", "legacy"], ["macos", "8.1", "current"],
      ["macos", "8.2", "current"], ["macos", "8.3", "current"],
      ["macos", "8.4", "current"], ["macos", "8.5", "current"]
    ])
    and (.deps.include | length == 4)
    and (.lines == ["7.4", "8.0", "8.1", "8.2", "8.3", "8.4", "8.5"])
    and (.oses == ["linux", "macos"])
    and (.publishable | not)
  ' <<<"$smoke" >/dev/null
done
printf 'plan self-test: push/PR smoke, stable order and deduplication OK\n'

version=$(jq -er '.entries[] | select(.name == "php" and (.version | startswith("8.5."))) | .version' "$lock")
build=$(jq -er '.lines[] | select(.line == "8.5") | .build' "$manifest")

# Linux only: a clean build holds exactly the Linux platform; macOS is paused
# for publishing but still builds for tests.
plan=$tmp/linux/build/php/plan-matrix.sh
bash "$plan" workflow_dispatch '8.5' linux true | jq -e --arg version "$version-$build" '
  .publishable
  and ([.php.include[] | [.os, .arch, .line, .version]] == [["linux", "x86_64", "8.5", $version]])
  and ([.deps.include[] | [.os, .stack]] == [["linux", "current"]])
  and (.lines == ["8.5"]) and (.oses == ["linux"])
' >/dev/null
reject "$tmp/linux" 'may use only the active OSes of catalog/platforms.json (linux); paused: macos' \
  workflow_dispatch '8.5' 'linux macos' true
reject "$tmp/linux" 'paused: macos' workflow_dispatch '8.5' macos true
bash "$plan" workflow_dispatch '8.5' macos false | jq -e '
  (.publishable | not)
  and ([.php.include[] | [.os, .line]] == [["macos", "8.5"]]) and (.oses == ["macos"])
' >/dev/null
bash "$plan" release | jq -e '
  .publishable and (.php.include | length == 6)
  and all(.php.include[]; .os == "linux" and .arch == "x86_64")
  and (.lines == ["8.0", "8.1", "8.2", "8.3", "8.4", "8.5"]) and (.oses == ["linux"])
' >/dev/null
# The end-of-life lines plan like the others: 8.0 on the legacy stack, 8.1
# on the current one, each with its own dated release version.
bash "$plan" workflow_dispatch '8.0 8.1' linux true | jq -e --slurpfile manifest "$manifest" \
  --slurpfile lock "$lock" '
  [$manifest[0].lines[] | select(.line == "8.0" or .line == "8.1") | .line as $line
   | "\($lock[0].entries[] | select(.name == "php" and (.version | startswith($line + "."))) | .version)-\(.build)"]
  as $versions
  | .publishable
  and ([.php.include[] | [.line, .stack, .version]] == [
    ["8.0", "legacy", $versions[0]], ["8.1", "current", $versions[1]]
  ])
  and ([.deps.include[] | [.os, .stack]] == [["linux", "current"], ["linux", "legacy"]])
' >/dev/null
printf 'plan self-test: Linux only: a clean Linux build is publishable, a paused OS is refused for clean and planned for tests, the end-of-life lines plan on their stacks OK\n'

# Linux and macOS: the two-OS path still works.
plan=$tmp/both/build/php/plan-matrix.sh
clean=$(bash "$plan" workflow_dispatch '8.5' 'linux macos' true)
jq -e --arg version "$version-$build" '
  (.php.include | length == 2)
  and all(.php.include[]; .line == "8.5" and .stack == "current" and .version == $version)
  and ([.deps.include[] | [.os, .stack]] == [["linux", "current"], ["macos", "current"]])
  and (.lines == ["8.5"]) and (.oses == ["linux", "macos"]) and .publishable
' <<<"$clean" >/dev/null
bash "$plan" workflow_dispatch '7.4' macos false | jq -e '
  ([.tool.include[].os] == ["linux", "macos"])
  and ([.deps.include[] | [.os, .stack]] == [["macos", "legacy"]])
  and ([.php.include[] | [.os, .line]] == [["macos", "7.4"]])
' >/dev/null
printf 'plan self-test: Linux and macOS: selected stacks, release version, full clean and partial smoke OK\n'

release=$(bash "$plan" release)
jq -e --slurpfile manifest "$manifest" --slurpfile lock "$lock" '
  ($manifest[0].lines
   | map(select(.ci_only | not)
         | . as $line
         | $lock[0].entries[] as $pin
         | select($pin.name == "php"
                  and (($pin.version | split(".")[:-1] | join(".")) == $line.line))
         | "\($pin.version)-\($line.build)")
   | sort) as $versions
  | (.php.include | length == 12)
  and (([.php.include[].version] | unique | sort) == $versions)
  and ([.php.include[].line] | unique == ["8.0", "8.1", "8.2", "8.3", "8.4", "8.5"])
  and all(.php.include[]; .stack == (if .line == "8.0" then "legacy" else "current" end))
  and ([.php.include[] | "\(.os)-\(.arch)"] | unique == ["linux-x86_64", "macos-aarch64"])
  and (.lines == ["8.0", "8.1", "8.2", "8.3", "8.4", "8.5"])
  and (.oses == ["linux", "macos"]) and .publishable
' <<<"$release" >/dev/null
printf 'plan self-test: release plan excludes CI-only lines and keeps every active platform OK\n'

reject "$tmp/both" 'choose at least one' workflow_dispatch ' ' linux false
reject "$tmp/both" 'choose at least one' workflow_dispatch 8.5 ' ' false
reject "$tmp/both" 'unknown PHP line' workflow_dispatch '8.5 *' linux false
reject "$tmp/both" 'unknown PHP line' workflow_dispatch '8.5 7.9' linux false
reject "$tmp/both" 'unknown OS' workflow_dispatch 8.5 'linux windows' false
reject "$tmp/both" 'clean must be true or false' workflow_dispatch 8.5 linux TRUE
reject "$tmp/both" 'needs every active platform' workflow_dispatch 8.5 linux true
reject "$tmp/both" 'needs every active platform' workflow_dispatch 8.5 macos true
reject "$tmp/both" 'CI-only PHP line' workflow_dispatch '7.4 8.5' 'linux macos' true
printf 'plan self-test: empty/unknown filters, partial clean and CI-only clean refused\n'

# Add a synthetic line without touching the production policy. Its stack is
# only needed on Linux, and the version must follow the lock and its dated
# build.
syn=$tmp/both
jq '.lines += [{line: "9.9", stack: "current", platforms: ["linux-x86_64"], ci_only: false, build: "20261227-01"}]' \
  "$manifest" >"$syn/catalog/php-lines.json"
jq '.entries += [{name: "php", version: "9.9.7"}]' "$lock" >"$syn/catalog/sources.lock.json"
bash "$plan" workflow_dispatch '7.4 9.9' 'linux macos' false | jq -e '
  (.php.include | length == 3)
  and ([.deps.include[] | [.os, .stack]] == [
    ["linux", "current"], ["linux", "legacy"], ["macos", "legacy"]
  ])
  and ([.php.include[] | select(.line == "9.9") | [.os, .version]] == [["linux", "9.9.7-20261227-01"]])
' >/dev/null
reject "$syn" 'no eligible build' workflow_dispatch '9.9' macos false
reject "$syn" 'one shared OS scope' workflow_dispatch '8.5 9.9' 'linux macos' true
# A line built only for a paused OS cannot be released.
printf '{"schema": 1, "active": ["macos"]}\n' >"$syn/catalog/platforms.json"
reject "$syn" 'no eligible build' release
printf '{"schema": 1, "active": ["linux", "macos"]}\n' >"$syn/catalog/platforms.json"
cp "$lock" "$syn/catalog/sources.lock.json"
reject "$syn" 'exactly one valid source pin' workflow_dispatch '9.9' linux false
jq '.lines[0].platforms += ["windows-x86_64"]' "$manifest" >"$syn/catalog/php-lines.json"
reject "$syn" 'invalid line, stack, build, CI-only flag or platform policy' push
# A build part the app cannot read, or the old numeric revision, is refused.
for bad in '"ck0"' '"20261232-01"' '"20261227-01-ck1"' '3'; do
  jq --argjson build "$bad" '.lines[0].build = $build' "$manifest" >"$syn/catalog/php-lines.json"
  reject "$syn" 'invalid line, stack, build, CI-only flag or platform policy' push
done
printf 'plan self-test: manifest changes affect pairings; mixed clean scope, paused-only line, missing pin, unsupported platform and bad build refused\n'
