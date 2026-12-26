#!/usr/bin/env bash
set -euo pipefail

repo_root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo_root"
target_dir="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/omarchy-spotify-v2/target}"

echo "==> Rust formatting, Clippy, and tests"
cargo fmt --manifest-path backend/Cargo.toml --all -- --check
CARGO_TARGET_DIR="$target_dir" cargo clippy --manifest-path backend/Cargo.toml --workspace --all-targets -- -D warnings
CARGO_TARGET_DIR="$target_dir" cargo test --manifest-path backend/Cargo.toml --workspace

echo "==> Omarchy plugin validation"
omarchy plugin validate "$repo_root"

echo "==> QML lint"
mapfile -t qml_files < <(find Service.qml BarWidget.qml Panel.qml qml -type f \( -name '*.qml' -o -name '*.js' \) | sort)
qmllint -I /usr/share/omarchy/shell "${qml_files[@]}"

echo "==> Qt Quick tests"
QT_QPA_PLATFORM=offscreen /usr/lib/qt6/bin/qmltestrunner \
  -input tests/qml \
  -import "$repo_root" \
  -o -,txt

echo "==> Quickshell integration tests"
bash packaging/scripts/test-quickshell.sh

echo "==> LAN helper and shell script syntax"
python3 packaging/helpers/spotify-connect-device.py self-test >/dev/null
bash -n packaging/scripts/runtime.sh packaging/scripts/uninstall.sh packaging/scripts/test.sh

echo "==> Forbidden heavyweight dependency scan"
if rg -n 'QtWebEngine|WebEngineView|WebView|playerctl|node_modules' \
  --glob '*.qml' --glob '*.js' --glob '*.sh' --glob '*.service' \
  --glob '!packaging/scripts/test.sh' .; then
  echo "test.sh: forbidden heavyweight runtime dependency found" >&2
  exit 1
fi

echo "All v2 Engine and UI checks passed."
