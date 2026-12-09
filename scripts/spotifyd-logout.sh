#!/usr/bin/env bash
set -euo pipefail

# Remove only the native session's exact durable and legacy credential files.
state_root=${XDG_STATE_HOME:-"$HOME/.local/state"}
cache_root=${XDG_CACHE_HOME:-"$HOME/.cache"}
config_root=${XDG_CONFIG_HOME:-"$HOME/.config"}

[[ $state_root == /* && $state_root != / && $cache_root == /* && $cache_root != / ]] || {
  echo "spotifyd-logout.sh: refusing an unsafe credential path" >&2
  exit 3
}

credentials_root="$state_root/omarchy-spotify"
credential_files=(
  "$credentials_root/oauth/credentials.json"
  "$credentials_root/zeroconf/credentials.json"
  "$cache_root/spotifyd/oauth/credentials.json"
  "$cache_root/spotifyd/zeroconf/credentials.json"
)
config_path="$config_root/omarchy-spotify/spotifyd.conf"
config_status=0
if [[ -e $config_path ]]; then
  # Native playback uses [global]. The fallback also accepts [spotifyd].
  if ! legacy_roots=$(/usr/bin/python3 - "$config_path" <<'PY'
from pathlib import Path
import sys
import tomllib

with open(sys.argv[1], "rb") as config:
    parsed = tomllib.load(config)

roots = set()
invalid = False
for section in ("global", "spotifyd"):
    settings = parsed.get(section, {})
    if not isinstance(settings, dict):
        invalid = True
        continue
    cache_path = settings.get("cache_path")
    if cache_path is None:
        continue
    if (not isinstance(cache_path, str) or not cache_path.startswith("/")
            or "\n" in cache_path or "\0" in cache_path
            or Path(cache_path).resolve() == Path("/")):
        invalid = True
        continue
    if cache_path not in roots:
        roots.add(cache_path)
        print(cache_path)
sys.exit(invalid)
PY
  ); then
    echo "spotifyd-logout.sh: could not verify all configured credential paths" >&2
    config_status=3
  fi
  while IFS= read -r legacy_root; do
    [[ -n $legacy_root ]] || continue
    credential_files+=("$legacy_root/oauth/credentials.json" "$legacy_root/zeroconf/credentials.json")
  done <<<"$legacy_roots"
fi

for unit in omarchy-spotify.service omarchy-spotifyd.service; do
  if ! systemctl --user stop "$unit" 2>/dev/null; then
    [[ $(systemctl --user show --property=LoadState --value "$unit") == not-found ]] || exit 1
  fi
done
rm -f -- "${credential_files[@]}"
exit "$config_status"
