#!/usr/bin/env bash
set -euo pipefail

# Omarchy Spotify v2 runtime management: check, build/install binary, install
# systemd user socket+service (never enabled at login), and start socket on demand.

repo_root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
install_dir="$HOME/.local/lib/omarchy-spotify"
binary_path="$install_dir/omarchy-spotify-backend"
helper_dst="$install_dir/spotify-connect-device.py"
helper_src="$repo_root/packaging/helpers/spotify-connect-device.py"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
target_dir="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/omarchy-spotify/target}"

install_units() {
  mkdir -p "$unit_dir"
  install -m 0644 "$repo_root/packaging/systemd/omarchy-spotify.socket" "$unit_dir/omarchy-spotify.socket"
  install -m 0644 "$repo_root/packaging/systemd/omarchy-spotify.service" "$unit_dir/omarchy-spotify.service"
  systemctl --user daemon-reload
}

build_local() {
  command -v cargo >/dev/null 2>&1 || {
    echo "Cargo is required to build Omarchy Spotify's native backend from source." >&2
    exit 1
  }
  mkdir -p "$install_dir" "$target_dir"
  local staged=""
  trap 'if [[ -n "${staged:-}" && -e "$staged" ]]; then rm -f -- "$staged"; fi' RETURN
  (
    cd -- "$repo_root"
    CARGO_TARGET_DIR="$target_dir" cargo build --release --locked --manifest-path "$repo_root/backend/Cargo.toml"
  )
  staged="$binary_path.new.$$"
  install -m 0755 "$target_dir/release/omarchy-spotify-backend" "$staged"
  "$staged" --version >/dev/null
  mv -f -- "$staged" "$binary_path"
  staged=""
  if [[ -f $helper_src ]]; then
    install -m 0755 "$helper_src" "$helper_dst"
  fi
  install_units
}

case "${1:-check}" in
  check)
    if [[ -x $binary_path ]] && [[ -f "$unit_dir/omarchy-spotify.socket" ]] && [[ -f "$unit_dir/omarchy-spotify.service" ]]; then
      "$binary_path" check
    else
      echo '{"installed":false}'
      exit 1
    fi
    ;;
  install)
    build_local
    systemctl --user start omarchy-spotify.socket
    ;;
  start-socket)
    if [[ ! -f "$unit_dir/omarchy-spotify.socket" ]]; then
      install_units
    fi
    systemctl --user start omarchy-spotify.socket
    ;;
  stop)
    systemctl --user stop omarchy-spotify.socket omarchy-spotify.service 2>/dev/null || true
    ;;
  *)
    echo "Usage: $0 {check|install|start-socket|stop}" >&2
    exit 2
    ;;
esac
