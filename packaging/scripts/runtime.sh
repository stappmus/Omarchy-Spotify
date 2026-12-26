#!/usr/bin/env bash
set -euo pipefail

# Omarchy Spotify v2 runtime management: check, install (attested GitHub
# release with locked local Cargo fallback), install systemd user
# socket+service (never enabled at login), and start socket on demand.

repo_root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
install_dir="${OMARCHY_SPOTIFY_RUNTIME_DIR:-$HOME/.local/lib/omarchy-spotify}"
binary_path="$install_dir/omarchy-spotify-backend"
helper_dst="$install_dir/spotify-connect-device.py"
helper_src="$repo_root/packaging/helpers/spotify-connect-device.py"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
target_dir="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/omarchy-spotify/target}"
repository="stappmus/Omarchy-Spotify"
workflow_identity="https://github.com/$repository/.github/workflows/release-backend.yml"
architecture=$(uname -m)

staged_binary=""
download_dir=""
release_asset=""
verified_release=""

cleanup() {
  if [[ -n ${staged_binary:-} && -e $staged_binary ]]; then
    rm -f -- "$staged_binary"
  fi
  if [[ -n ${download_dir:-} ]]; then
    [[ -z ${release_asset:-} ]] || rm -f -- "$download_dir/$release_asset"
    rm -f -- "$download_dir/SHA256SUMS"
    rmdir -- "$download_dir" 2>/dev/null || true
  fi
}
trap cleanup EXIT

manifest_version() {
  command -v python3 >/dev/null 2>&1 || return 1
  local version
  version=$(python3 -c \
    'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' \
    "$repo_root/manifest.json" 2>/dev/null) || return 1
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]] || return 1
  printf '%s\n' "$version"
}

install_units() {
  mkdir -p "$unit_dir"
  install -m 0644 "$repo_root/packaging/systemd/omarchy-spotify.socket" "$unit_dir/omarchy-spotify.socket"
  install -m 0644 "$repo_root/packaging/systemd/omarchy-spotify.service" "$unit_dir/omarchy-spotify.service"
  systemctl --user daemon-reload
}

stop_legacy_and_current() {
  # Stop any legacy v1 session worker or unit cleanly before swapping binaries.
  # Stop each unit individually: systemctl aborts the whole command if any
  # listed unit does not exist.
  pkill -TERM -f '[o]marchy-spotify-backend session' 2>/dev/null || true
  local unit
  for unit in omarchy-spotify.socket omarchy-spotify.service omarchy-spotifyd.service; do
    systemctl --user stop "$unit" 2>/dev/null || true
  done
  systemctl --user disable omarchy-spotifyd.service 2>/dev/null || true
  rm -f -- "$unit_dir/omarchy-spotifyd.service"
}

download_verified_release() {
  local version expected_ref verified_commit checksum_line actual_hash expected_hash release_base

  for command_name in awk curl gh git python3 sha256sum stat; do
    command -v "$command_name" >/dev/null 2>&1 || return 1
  done
  [[ -z $(git -C "$repo_root" status --porcelain --untracked-files=normal \
    -- backend rust-toolchain.toml 2>/dev/null) ]] || return 1

  version=$(manifest_version) || return 1
  expected_ref="refs/tags/v$version"

  # Prefer the local release tag when present (allowing UI-only commits after
  # the tag whose backend/ and rust-toolchain.toml match the tagged commit).
  # When a plugin update fetched the branch without tags, verify against HEAD
  # directly; gh attestation verify still enforces exact tag + commit digest.
  if verified_commit=$(git -C "$repo_root" rev-parse "$expected_ref^{commit}" 2>/dev/null); then
    [[ $verified_commit =~ ^[0-9a-f]{40}$ ]] || return 1
    git -C "$repo_root" merge-base --is-ancestor "$verified_commit" HEAD 2>/dev/null || return 1
    git -C "$repo_root" diff --quiet "$verified_commit" HEAD -- backend rust-toolchain.toml || return 1
  else
    verified_commit=$(git -C "$repo_root" rev-parse HEAD 2>/dev/null) || return 1
    [[ $verified_commit =~ ^[0-9a-f]{40}$ ]] || return 1
  fi

  case $architecture in
    x86_64|aarch64) release_asset="omarchy-spotify-backend-$architecture" ;;
    *) return 1 ;;
  esac
  release_base="https://github.com/$repository/releases/download/v$version"
  download_dir=$(mktemp -d "${TMPDIR:-/tmp}/omarchy-spotify-release.XXXXXX")

  curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 \
    --connect-timeout 5 --max-time 60 --max-filesize 33554432 \
    -o "$download_dir/$release_asset" "$release_base/$release_asset" || return 1
  [[ $(stat -c '%s' "$download_dir/$release_asset") -le 33554432 ]] || return 1
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 \
    --connect-timeout 5 --max-time 60 --max-filesize 1048576 \
    -o "$download_dir/SHA256SUMS" "$release_base/SHA256SUMS" || return 1
  [[ $(stat -c '%s' "$download_dir/SHA256SUMS") -le 1048576 ]] || return 1

  checksum_line=$(awk -v asset="$release_asset" \
    '$2 == asset || $2 == "*" asset { print $1; exit }' \
    "$download_dir/SHA256SUMS")
  [[ $checksum_line =~ ^[0-9a-f]{64}$ ]] || return 1
  actual_hash=$(sha256sum -- "$download_dir/$release_asset") || return 1
  expected_hash=${actual_hash%% *}
  [[ $expected_hash == "$checksum_line" ]] || {
    echo "Release checksum did not match for $release_asset; discarding download." >&2
    return 2
  }

  GH_PROMPT_DISABLED=1 gh attestation verify "$download_dir/$release_asset" \
    --repo "$repository" \
    --cert-identity "$workflow_identity@$expected_ref" \
    --source-ref "$expected_ref" \
    --source-digest "$verified_commit" \
    --deny-self-hosted-runners >/dev/null 2>&1 || {
    echo "Release attestation could not be verified for $release_asset; discarding download." >&2
    return 2
  }

  verified_release="$download_dir/$release_asset"
}

build_local_artifact() {
  command -v cargo >/dev/null 2>&1 || {
    echo "Cargo is required to build Omarchy Spotify's native backend from source." >&2
    exit 1
  }
  mkdir -p "$target_dir"
  local source_date_epoch
  source_date_epoch=$(git -C "$repo_root" log -1 --format=%ct 2>/dev/null || printf '0')
  (
    cd -- "$repo_root"
    SOURCE_DATE_EPOCH="$source_date_epoch" \
    CARGO_INCREMENTAL=0 \
    CARGO_TARGET_DIR="$target_dir" \
      cargo build --release --locked --manifest-path "$repo_root/backend/Cargo.toml"
  )
}

install_runtime() {
  local artifact="" verification_status=0
  if [[ ${OMARCHY_SPOTIFY_BUILD_FROM_SOURCE:-0} != 1 ]]; then
    if download_verified_release; then
      artifact="$verified_release"
      printf 'Verified attested playback backend release (%s).\n' "$architecture" >&2
    else
      verification_status=$?
      if (( verification_status == 2 )); then
        echo "Downloaded release was not verified; falling back to a locked source build. No downloaded executable was run." >&2
      else
        echo "Verified playback release unavailable; building locked source locally." >&2
      fi
    fi
  fi

  if [[ -z $artifact ]]; then
    build_local_artifact
    artifact="$target_dir/release/omarchy-spotify-backend"
  fi

  install -d -m 700 -- "$install_dir"
  staged_binary="$binary_path.new.$$"
  install -m 0755 -- "$artifact" "$staged_binary"
  "$staged_binary" --version >/dev/null

  stop_legacy_and_current
  mv -f -- "$staged_binary" "$binary_path"
  staged_binary=""
  if [[ -f $helper_src ]]; then
    install -m 0755 -- "$helper_src" "$helper_dst"
  fi
  install_units
  systemctl --user start omarchy-spotify.socket
}

check_runtime() {
  if [[ ! -x $binary_path ]] || [[ ! -f "$unit_dir/omarchy-spotify.socket" ]] || [[ ! -f "$unit_dir/omarchy-spotify.service" ]]; then
    echo '{"installed":false}'
    return 1
  fi
  local check_json expected_version
  if ! check_json=$("$binary_path" check 2>/dev/null); then
    echo '{"installed":false}'
    return 1
  fi
  expected_version=$(manifest_version 2>/dev/null || true)
  if [[ -n $expected_version ]] && command -v python3 >/dev/null 2>&1; then
    local status=0
    python3 - "$check_json" "$expected_version" <<'PY' || status=$?
import json, sys
try:
    data = json.loads(sys.argv[1])
except Exception:
    print('{"installed":false}')
    sys.exit(1)
expected = sys.argv[2]
installed = str(data.get("backend_version") or "")
if installed and installed != expected:
    data["update_required"] = True
    data["expected_version"] = expected
    print(json.dumps(data, separators=(",", ":")))
    sys.exit(3)
print(json.dumps(data, separators=(",", ":")))
PY
    return "$status"
  fi
  printf '%s\n' "$check_json"
}

case "${1:-check}" in
  check)
    check_runtime
    ;;
  install)
    install_runtime
    ;;
  start-socket)
    if [[ ! -f "$unit_dir/omarchy-spotify.socket" ]]; then
      install_units
    fi
    systemctl --user start omarchy-spotify.socket
    ;;
  stop)
    systemctl --user stop omarchy-spotify.socket 2>/dev/null || true
    systemctl --user stop omarchy-spotify.service 2>/dev/null || true
    ;;
  *)
    echo "Usage: $0 {check|install|start-socket|stop}" >&2
    exit 2
    ;;
esac
