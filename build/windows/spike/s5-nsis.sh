#!/usr/bin/env bash
# S5 of the Windows research spike: reads the NSIS template of the pinned Tauri
# bundler (no build; round 42's checkpoint 0c builds the installer). Records the
# installer hook order against the running-app check and what bundleVCRuntime
# adds. Research only.
#   s5-nsis.sh <tauri-checkout> <ckm-dev-checkout>
# Needs: FRAGMENT, TAURI_CLI_VERSION, TAURI_COMMIT.
set -euo pipefail

tauri=$1 repo=$2
: "${FRAGMENT:?}" "${TAURI_CLI_VERSION:?}" "${TAURI_COMMIT:?}"
bundler="$tauri/crates/tauri-bundler/src/bundle/windows"
nsis="$bundler/nsis"

out() { printf '%s\n' "$@" >>"$FRAGMENT"; }
block() { # <title>; the body on stdin
  out '' "$1:" '' '```text'
  cat >>"$FRAGMENT"
  out '```' ''
}

out '### The pinned Tauri CLI' ''
locked=$({ grep -A2 "^      '@tauri-apps/cli':" "$repo/pnpm-lock.yaml" || true; } | sed -n 's/^ *version: //p' | head -1)
cli=$(sed -n 's/^version = "\(.*\)"/\1/p' "$tauri/crates/tauri-cli/Cargo.toml" | head -1)
if [ "$locked" = "$TAURI_CLI_VERSION" ]; then
  out "- **PASS** pnpm-lock.yaml pins @tauri-apps/cli $locked"
else
  out "- **FAIL** pnpm-lock.yaml pins @tauri-apps/cli '$locked', the spike reads $TAURI_CLI_VERSION: update TAURI_CLI_VERSION and TAURI_COMMIT"
fi
out "- Tauri commit $TAURI_COMMIT (tag tauri-cli-v$TAURI_CLI_VERSION); crates/tauri-cli/Cargo.toml says $cli"
out "- Template: https://github.com/tauri-apps/tauri/blob/$TAURI_COMMIT/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi"

out '' '### Hook order' ''
{ grep -nE 'NSIS_HOOK_|CheckIfAppIsRunning|^Section|^SectionEnd|^Function \.on|^Function un\.on' "$nsis/installer.nsi" || true; } |
  block 'installer.nsi: sections, hooks and the running-app check (line numbers)'

# The first line of each marker inside one section.
order() { # <section> <hook>
  awk -v sec="$1" -v hook="$2" '
    $0 ~ "^Section " sec "$" { s = 1 }
    s && /^SectionEnd/ { s = 0 }
    s && $0 ~ "insertmacro " hook && !h { h = NR }
    s && /CheckIfAppIsRunning/ && !c { c = NR }
    END { print h + 0, c + 0 }' "$nsis/installer.nsi"
}
for pair in 'Install NSIS_HOOK_PREINSTALL' 'Uninstall NSIS_HOOK_PREUNINSTALL'; do
  read -r section hook <<<"$pair"
  read -r h c < <(order "$section" "$hook")
  if [ "$h" -gt 0 ] && [ "$c" -gt 0 ]; then
    if [ "$h" -lt "$c" ]; then when=before; else when=after; fi
    out "- **NOTE** Section $section: $hook (line $h) runs **$when** CheckIfAppIsRunning (line $c)"
  else
    out "- **FAIL** Section $section: $hook at line $h, CheckIfAppIsRunning at line $c (0 = not found)"
  fi
done

sed -n '/^!macro CheckIfAppIsRunning/,/^!macroend/p' "$nsis/utils.nsh" | block 'utils.nsh: CheckIfAppIsRunning'
{ grep -nE 'UpdateMode|/UPDATE|PassiveMode|/P\b|/NS\b|/R\b' "$nsis/installer.nsi" || true; } | head -40 |
  block 'installer.nsi: update and silent-mode lines'

out '' '### bundleVCRuntime' ''
{ grep -rn -E 'bundle_vc_runtime|bundleVCRuntime|vc_runtime_dlls' "$tauri/crates/tauri-bundler/src" "$tauri/crates/tauri-utils/src" || true; } |
  sed "s|^$tauri/||" | block 'Where it is read'
util=$(grep -rl 'fn vc_runtime_dlls' "$bundler" || true)
util=${util%%$'\n'*}
if [ -n "$util" ]; then
  sed -n '/fn vc_runtime_dlls/,/^}/p; /fn vc_redist_dir/,/^}/p; /fn vc_runtime_dir/,/^}/p' "$util" |
    block "${util#"$tauri"/}: where the DLLs come from"
fi
{ grep -n -B2 -A16 'bundle_vc_runtime' "$nsis/mod.rs" || true; } | block 'nsis/mod.rs around bundle_vc_runtime'
{ grep -n -B14 -A3 'pub bundle_vc_runtime' "$tauri/crates/tauri-utils/src/config.rs" || true; } | block 'tauri-utils config: the option and its default'
