#!/usr/bin/env bash
set -euo pipefail

root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
omarchy="${OMARCHY_PATH:-/usr/share/omarchy}"
sandbox=$(mktemp -d)
trap 'rm -rf -- "$sandbox"' EXIT
ln -s "$root/qml" "$sandbox/plugin"
ln -s "$omarchy/shell/Commons" "$sandbox/Commons"
ln -s "$omarchy/shell/Ui" "$sandbox/Ui"

for fixture in "$root"/tests/quickshell/*.qml; do
  cp "$fixture" "$sandbox/shell.qml"
  if ! env -u WAYLAND_DISPLAY QT_QPA_PLATFORM=offscreen timeout 15s \
    dbus-run-session -- qs --no-color -p "$sandbox" >"$sandbox/output" 2>&1 ||
    ! rg -q 'QUICKSHELL_TEST_PASS' "$sandbox/output"; then
    cat "$sandbox/output"
    exit 1
  fi
  printf 'Quickshell test passed: %s\n' "$(basename -- "$fixture")"
done
