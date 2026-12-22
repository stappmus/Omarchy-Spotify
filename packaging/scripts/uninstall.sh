#!/usr/bin/env bash
set -euo pipefail

# Cleanly removes Omarchy Spotify v2 units, binaries, caches, and plugin-owned
# state (stopping the socket BEFORE stopping the service so clients cannot
# reactivate it). Leaves unrelated software (e.g., spotifyd, Omasing) untouched.

unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/omarchy-spotify"
cache_dir="${XDG_CACHE_HOME:-$HOME/.cache}/omarchy-spotify"
runtime_dir="${XDG_RUNTIME_DIR:-/tmp}/omarchy-spotify"
install_dir="$HOME/.local/lib/omarchy-spotify"

safe_remove_dir() {
  local dir="$1"
  if [[ "$dir" != /* || "$dir" != */omarchy-spotify ]]; then
    echo "Refusing to remove unexpected path: $dir" >&2
    exit 1
  fi
  rm -rf -- "$dir"
}

# 1. Stop socket first so no reconnecting client can reactivate the daemon.
# Stop and disable each unit individually because systemctl aborts if any
# listed unit does not exist.
for unit in omarchy-spotify.socket omarchy-spotify.service omarchy-spotifyd.service; do
  systemctl --user stop "$unit" 2>/dev/null || true
done
for unit in omarchy-spotify.socket omarchy-spotify.service omarchy-spotifyd.service; do
  systemctl --user disable "$unit" 2>/dev/null || true
done

if systemctl --user is-active --quiet omarchy-spotify.service 2>/dev/null; then
  echo "Warning: omarchy-spotify.service is still active; waiting briefly..." >&2
  sleep 1
fi

rm -f -- \
  "$unit_dir/omarchy-spotify.socket" \
  "$unit_dir/omarchy-spotify.service" \
  "$unit_dir/omarchy-spotifyd.service"
systemctl --user daemon-reload 2>/dev/null || true

# 2. Remove plugin-owned binaries, runtime sockets, caches, and durable state.
safe_remove_dir "$install_dir"
safe_remove_dir "$runtime_dir"
safe_remove_dir "$cache_dir"
safe_remove_dir "$state_dir"

echo "Omarchy Spotify runtime, units, cache, and state removed."
