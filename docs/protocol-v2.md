# Omarchy Spotify — Protocol v2 Contract

Version: `2`  
Transport: Private Unix domain socket at `$XDG_RUNTIME_DIR/omarchy-spotify/daemon.sock` (mode `0600`, systemd socket-activated; overridable via `--socket-path` for dev/tests).  
Framing: Newline-delimited UTF-8 JSON (NDJSON), one JSON object per line, maximum line length `1_048_576` bytes (1 MiB) enforced while streaming.

This document is the shared contract between the **Rust Engine** (`backend/`) and the **QML UI** (`Service.qml`, `BarWidget.qml`, `Panel.qml`, `qml/`). Neither side may diverge from these field names or semantics without updating this contract and both implementations together.

---

## 1. Bootstrap Hint (Zero-Daemon Cold Start)

Path: `$XDG_STATE_HOME/omarchy-spotify/bootstrap.json` (non-secret startup hint, mode `0600`, atomic write).

```json
{
  "schema_version": 1,
  "protocol_version": 2,
  "has_credentials": true,
  "credential_store": "file",
  "observation_mode": "automatic",
  "last_account_display_name": "Kristian",
  "resume_preview": {
    "uri": "spotify:track:...",
    "title": "Under the Bridge",
    "artist": "Red Hot Chili Peppers",
    "album": "Blood Sugar Sex Magik",
    "artwork_url": "https://i.scdn.co/image/...",
    "duration_ms": 264306,
    "position_ms": 42000
  }
}
```

- If `bootstrap.json` is missing or `has_credentials == false`, the closed bar widget displays a neutral icon and starts **no daemon** until the user opens the player, invokes playback, or starts login.
- `bootstrap.json` is purely a cold-start hint; the daemon is always authoritative once connected.

---

## 2. Wire Envelope

### 2.1 Request (QML → Rust)
```json
{
  "v": 2,
  "id": 42,
  "method": "playback.set_volume",
  "account_gen": 1,
  "params": { "percent": 75, "live": true }
}
```
- `v`: Required integer, must equal `2`.
- `id`: Required client-chosen positive integer (`u64`), unique per in-flight request.
- `method`: Required namespaced string (`domain.action`).
- `account_gen`: Optional `u64` (required on account-scoped mutations; rejected with `stale_account` if mismatched).
- `params`: Optional JSON object (defaults to `{}`).

### 2.2 Response (Rust → QML)
Success:
```json
{
  "type": "response",
  "v": 2,
  "id": 42,
  "ok": true,
  "result": {}
}
```

Failure:
```json
{
  "type": "response",
  "v": 2,
  "id": 42,
  "ok": false,
  "error": {
    "code": "audio_key_unavailable",
    "message": "Spotify refused the audio key for this track on this computer. Try another device.",
    "retryable": false,
    "uncertain": false
  }
}
```

Standard `error.code` values:
- `unsupported_version`, `invalid_request`, `unknown_method`, `cancelled`, `timeout`, `busy`
- `unauthenticated`, `stale_account`, `premium_required`, `entitlement_unknown`, `offline`, `provider_incompatible`
- `device_unavailable`, `device_restricted`, `audio_key_unavailable`, `receiver_error`, `lan_error`
- `not_found`, `conflict`, `rate_limited`, `unsupported_feature`, `mutation_uncertain`, `internal_error`

### 2.3 Server-Pushed Event (Rust → QML)
```json
{
  "type": "event",
  "v": 2,
  "event": "playback.changed",
  "revision": 19,
  "data": { ... }
}
```
- `revision`: Monotonically increasing `u64` per daemon lifetime. If QML detects a gap or reconnects, it calls `system.get_snapshot` for full resync.

---

## 3. Canonical Domain Objects

### 3.1 `SystemState`
```json
{
  "protocol_version": 2,
  "backend_version": "2.0.0",
  "mock_mode": false,
  "observation_mode": "automatic",
  "idle_shutdown_minutes": 15,
  "device_name": "Omarchy Spotify",
  "bitrate_kbps": 320,
  "capabilities": {
    "listening_history": false,
    "top_rankings": false,
    "related_artists": false,
    "audiobooks": false,
    "lan_discovery": true,
    "sonos_control": true
  }
}
```
- `observation_mode`: `"automatic" | "always_connected" | "on_demand"`.

### 3.2 `AuthState`
```json
{
  "status": "connected",
  "account_gen": 1,
  "username": "user123",
  "display_name": "Kristian",
  "country": "NO",
  "avatar_url": "https://i.scdn.co/image/...",
  "credential_store": "file",
  "pairing_url": "",
  "pairing_code": "",
  "error_code": "",
  "error_message": ""
}
```
- `status`: `"unconfigured" | "restoring" | "signed_out" | "pairing" | "connected" | "offline" | "credential_rejected" | "entitlement_unknown" | "premium_required" | "provider_incompatible"`.

### 3.3 `ReceiverState`
```json
{
  "lifecycle": "ready",
  "explicitly_stopped": false,
  "device_id": "a1b2c3d4...",
  "device_name": "Omarchy Spotify",
  "bitrate_kbps": 320,
  "has_loaded_media": true,
  "error_code": "",
  "error_message": ""
}
```
- `lifecycle`: `"stopped" | "starting" | "ready" | "recovering" | "error"`.

### 3.4 `MediaItem`
Canonical normalized media entity used across playback, queue, collections, search, and detail views:
```json
{
  "kind": "track",
  "id": "3d9DChrdc6BOeFsbrZ3Is0",
  "uri": "spotify:track:3d9DChrdc6BOeFsbrZ3Is0",
  "name": "Under the Bridge",
  "subtitle": "Red Hot Chili Peppers",
  "artists": [
    { "id": "0L8ExT028jH3ddEcZwqJJ5", "uri": "spotify:artist:0L8ExT028jH3ddEcZwqJJ5", "name": "Red Hot Chili Peppers" }
  ],
  "album": {
    "id": "30Perjew8HyGkdSmqguYyg",
    "uri": "spotify:album:30Perjew8HyGkdSmqguYyg",
    "name": "Blood Sugar Sex Magik (Deluxe Edition)"
  },
  "duration_ms": 264306,
  "artwork_url": "https://i.scdn.co/image/ab67616d0000b273...",
  "playable": true,
  "explicit": false,
  "saved": true,
  "release_date": "1991-09-24",
  "owner_name": "",
  "editable": false,
  "owned": false,
  "item_count": 0,
  "snapshot_id": ""
}
```
- `kind`: `"track" | "episode" | "album" | "artist" | "playlist" | "show"`.
- `artwork_url`: Always either `""` or a validated canonical HTTPS URL from an approved Spotify CDN origin (`i.scdn.co`, `mosaic.scdn.co`, `image-cdn-*.spotifycdn.com`, `wrapped-images.spotifycdn.com`, `seeded-session-images.scdn.co`, `pickasso.spotifycdn.com`). QML renders all string fields as `Text.PlainText`.

### 3.5 `CollectionEntry` (Occurrence)
```json
{
  "occurrence_id": "pl:37i9dQZF1DX:0:3d9DChrdc6BOeFsbrZ3Is0",
  "source_index": 0,
  "added_at": "2026-08-15T18:20:00Z",
  "available": true,
  "item": { "...MediaItem..." }
}
```

### 3.6 `DeviceCapabilities` & `Device`
```json
{
  "id": "a1b2c3d4...",
  "name": "Living Room Sonos",
  "device_type": "Speaker",
  "is_local": false,
  "is_active": true,
  "is_selected": false,
  "reachability": "online",
  "volume_percent": 42,
  "activation_required": false,
  "lan_brand": "Sonos",
  "lan_model": "Era 100",
  "capabilities": {
    "play": "lan",
    "pause": "lan",
    "next": "lan",
    "previous": "lan",
    "seek": "lan",
    "volume": "lan",
    "shuffle": "lan",
    "repeat": "lan",
    "load_context": "connect",
    "add_to_queue": "connect",
    "transfer": "connect",
    "lan_activate": "lan"
  }
}
```
- Each capability value is `"local" | "connect" | "lan" | "unavailable"`.
- `reachability`: `"online" | "sleeping" | "activating" | "unavailable"`.
- `volume_percent`: `0..=100` or `null` if unknown.

### 3.7 `PlaybackState`
Separates **Observed** state from **Requested** pending intent so the UI never flickers or invents ownership:
```json
{
  "status": "playing",
  "active_device_id": "a1b2c3d4...",
  "active_device_name": "Omarchy Spotify",
  "active_is_local": true,
  "selected_device_id": "",
  "pending_operation": {
    "kind": "",
    "target_device_id": "",
    "target_device_name": "",
    "stage": ""
  },
  "item": { "...MediaItem or null..." },
  "occurrence_id": "occ-17",
  "context_uri": "spotify:playlist:...",
  "context_title": "Vietnam War Music",
  "context_kind": "playlist",
  "position_ms": 25400,
  "duration_ms": 334000,
  "position_observed_at_ms": 1798000000000,
  "playback_rate": 1.0,
  "volume_percent": 78,
  "muted": false,
  "shuffle": false,
  "repeat": "off",
  "capabilities": { "...DeviceCapabilities for effective target..." },
  "error_code": "",
  "error_message": "",
  "resume_preview": null
}
```
- `status`: `"unavailable" | "idle" | "resolving" | "starting" | "loading" | "playing" | "paused" | "buffering" | "transferring" | "recovering" | "error"`.
- `repeat`: `"off" | "context" | "track"`.
- QML interpolates displayed progress from `position_ms + (now - position_observed_at_ms) * playback_rate` ONLY when `status == "playing"` and a progress indicator is visible.

### 3.8 `QueueState`
```json
{
  "current": { "...CollectionEntry or null..." },
  "upcoming": [ { "...CollectionEntry..." } ],
  "complete": false
}
```

### 3.9 `SleepState`
```json
{
  "mode": "minutes",
  "ends_at_ms": 1798001800000,
  "remaining_secs": 1800,
  "target_occurrence_id": ""
}
```
- `mode`: `"off" | "minutes" | "track" | "context"`.

### 3.10 `CollectionPage`
```json
{
  "collection_key": "playlist:37i9dQZF1DX",
  "kind": "playlist",
  "title": "Vietnam War Music",
  "subtitle": "26 items",
  "description": "",
  "artwork_url": "https://...",
  "context_uri": "spotify:playlist:37i9dQZF1DX",
  "snapshot_id": "AAAA...",
  "editable": true,
  "owned": true,
  "items": [ { "...CollectionEntry..." } ],
  "total": 26,
  "offset": 0,
  "next_cursor": "",
  "complete": true,
  "filter": "",
  "sort": "default",
  "scanned_pages": 1,
  "scan_paused": false,
  "unavailable_notice": ""
}
```

### 3.11 `DetailPage` (Artist / Album / Show)
```json
{
  "kind": "artist",
  "item": { "...MediaItem..." },
  "followers": 38400000,
  "saved": true,
  "sections": [
    {
      "id": "top_tracks",
      "title": "Top songs",
      "layout": "list",
      "entries": [ { "...CollectionEntry..." } ],
      "next_cursor": ""
    },
    {
      "id": "albums",
      "title": "Albums & EPs",
      "layout": "grid",
      "entries": [ { "...CollectionEntry..." } ],
      "next_cursor": ""
    }
  ]
}
```

### 3.12 `HomePage`
```json
{
  "continue_listening": { "...MediaItem or null..." },
  "local_recent": [ { "...CollectionEntry..." } ],
  "recent_playlists": [ { "...MediaItem..." } ],
  "saved_albums": [ { "...MediaItem..." } ],
  "discover_playlists": [ { "...MediaItem..." } ],
  "followed_artists": [ { "...MediaItem..." } ],
  "local_history_note": "Recently played through Omarchy Spotify on this device."
}
```

---

## 4. RPC Methods

### 4.1 System & Lifecycle
| Method | Params | Result |
| --- | --- | --- |
| `system.hello` | `{ "client_name": "omarchy-shell", "client_version": "2.0.0", "surfaces_visible": false }` | `{ "revision": u64, "snapshot": FullSnapshot }` |
| `system.get_snapshot` | `{}` | `{ "revision": u64, "snapshot": FullSnapshot }` |
| `system.set_demand` | `{ "surfaces_visible": bool, "devices_visible": bool }` | `{}` |
| `system.update_config` | `{ "device_name"?: string, "bitrate_kbps"?: u16, "idle_shutdown_minutes"?: u32, "observation_mode"?: string }` | `{ "system": SystemState }` |
| `system.cancel` | `{ "request_id": u64 }` | `{ "cancelled": bool }` |
| `system.diagnostics` | `{}` | `{ "report": string, "structured": { ... } }` (redacted) |

`FullSnapshot` contains: `{ system, auth, receiver, playback, devices, queue, sleep, sidebar_playlists }`.

### 4.2 Authentication
| Method | Params | Result |
| --- | --- | --- |
| `auth.restore` | `{}` | `{ "auth": AuthState }` |
| `auth.begin_login` | `{}` | `{ "auth": AuthState }` (pushes `auth.changed` with `pairing_url` + `pairing_code`, then final `connected` / error) |
| `auth.cancel_login` | `{}` | `{ "auth": AuthState }` |
| `auth.logout` | `{}` | `{ "auth": AuthState }` |

### 4.3 Playback & Queue
| Method | Params | Result |
| --- | --- | --- |
| `playback.play` | `{}` | `{ "playback": PlaybackState }` |
| `playback.pause` | `{}` | `{ "playback": PlaybackState }` |
| `playback.toggle` | `{}` | `{ "playback": PlaybackState }` |
| `playback.stop_local` | `{}` | `{ "receiver": ReceiverState, "playback": PlaybackState }` |
| `playback.next` | `{}` | `{ "playback": PlaybackState }` |
| `playback.previous` | `{}` | `{ "playback": PlaybackState }` |
| `playback.seek` | `{ "position_ms": u32 }` | `{ "playback": PlaybackState }` |
| `playback.set_volume` | `{ "percent": u8, "live"?: bool }` | `{ "volume_percent": u8 }` |
| `playback.adjust_volume` | `{ "delta": i8 }` | `{ "volume_percent": u8 }` |
| `playback.toggle_mute` | `{}` | `{ "muted": bool, "volume_percent": u8 }` |
| `playback.set_shuffle` | `{ "enabled": bool }` | `{ "shuffle": bool }` |
| `playback.set_repeat` | `{ "mode": "off" \| "context" \| "track" }` | `{ "repeat": string }` |
| `playback.load` | `{ "context_uri"?: string, "uris"?: [string], "offset_uri"?: string, "offset_occurrence_id"?: string, "offset_index"?: u32, "position_ms"?: u32, "play"?: bool, "device_id"?: string }` | `{ "playback": PlaybackState, "truncated_limit"?: u32 }` |
| `playback.resume_last` | `{}` | `{ "playback": PlaybackState }` |
| `playback.start_radio` | `{ "seed_uri": string, "seed_name"?: string, "seed_artist"?: string }` | `{ "source": "spotify_radio" \| "recommendations" \| "artist_fallback", "title": string, "playback": PlaybackState }` |
| `queue.get` | `{}` | `{ "queue": QueueState }` |
| `queue.add` | `{ "uri": string }` | `{}` |
| `queue.move` | `{ "owner_id": string, "expected": string[], "from": integer, "to": integer }` | `{ "queue": QueueState }` or `{}` |

`queue.get` includes the owner ID and the ordered IDs of the published manual queue entries.
A move uses that exact order and zero-based final indices. The active local receiver
validates the order immediately before moving the entry. A changed order or owner
returns `conflict`. Remote playback and context-generated tracks are excluded.

### 4.4 Devices & LAN
| Method | Params | Result |
| --- | --- | --- |
| `devices.list` | `{ "refresh"?: bool }` | `{ "devices": [Device] }` |
| `devices.discover_lan` | `{}` | `{ "devices": [Device], "partial": bool }` |
| `devices.select` | `{ "device_id": string }` | `{ "devices": [Device], "playback": PlaybackState }` |
| `devices.transfer` | `{ "device_id": string, "play"?: bool }` | `{ "playback": PlaybackState }` |
| `devices.activate_lan` | `{ "device_id": string }` | `{ "devices": [Device] }` |

### 4.5 Collections, Details, Search, Library & Playlists
| Method | Params | Result |
| --- | --- | --- |
| `home.get` | `{ "refresh"?: bool }` | `HomePage` |
| `home.clear_local_history` | `{}` | `HomePage` |
| `collections.get` | `{ "kind": string, "id"?: string, "cursor"?: string, "limit"?: u32, "sort"?: string, "filter"?: string, "scan_limit"?: u32, "refresh"?: bool }` | `CollectionPage` |
| `detail.get` | `{ "kind": "artist" \| "album" \| "show", "id": string, "refresh"?: bool }` | `DetailPage` |
| `search.query` | `{ "query": string, "types": ["track" \| "album" \| "artist" \| "playlist" \| "show" \| "episode"], "cursor"?: string, "limit"?: u32 }` | `{ "query": string, "results": { "<type>": CollectionPage } }` |
| `library.check` | `{ "uris": [string] }` | `{ "saved": { "<uri>": bool } }` |
| `library.set_saved` | `{ "uris": [string], "saved": bool }` | `{ "saved": { "<uri>": bool } }` |
| `playlists.create` | `{ "name": string, "public"?: bool, "description"?: string }` | `{ "playlist": MediaItem }` |
| `playlists.add_items` | `{ "playlist_id": string, "uris": [string], "position"?: u32 }` | `{ "snapshot_id": string }` |
| `playlists.remove_items` | `{ "playlist_id": string, "snapshot_id": string, "occurrences": [{ "uri": string, "source_index": u32, "occurrence_id"?: string }] }` | `{ "snapshot_id": string }` |
| `playlists.reorder` | `{ "playlist_id": string, "snapshot_id": string, "range_start": u32, "insert_before": u32, "range_length"?: u32 }` | `{ "snapshot_id": string }` |
| `playlists.make_editable_copy` | `{ "playlist_id": string, "name"?: string }` | `{ "playlist": MediaItem, "copied_count": u32, "omitted_count": u32, "original_removed": bool }` |

### 4.6 Sleep Timer
| Method | Params | Result |
| --- | --- | --- |
| `sleep.set` | `{ "mode": "minutes" \| "track" \| "context", "minutes"?: u32 }` | `{ "sleep": SleepState }` |
| `sleep.clear` | `{}` | `{ "sleep": SleepState }` |

---

## 5. Server-Pushed Events

| Event Name | Payload (`data`) | When Emitted |
| --- | --- | --- |
| `system.changed` | `SystemState` | Config/observation mode updated |
| `auth.changed` | `AuthState` | Login pairing code, login success, logout, offline/error |
| `receiver.changed` | `ReceiverState` | Local audio worker starts, connects, fails, or stops |
| `playback.changed` | `PlaybackState` | Track/status/position-anchor/volume/shuffle/repeat/target change |
| `devices.changed` | `{ "devices": [Device] }` | Connect cluster update or LAN discovery finishes |
| `queue.changed` | `QueueState` | Queue changes |
| `library.saved_changed` | `{ "saved": { "<uri>": bool } }` | Track/album/artist/show saved or unsaved |
| `playlists.changed` | `{ "sidebar_playlists": [MediaItem], "changed_playlist_id"?: string }` | Playlist created, edited, copied, or removed |
| `sleep.changed` | `SleepState` | Sleep timer set, cleared, or triggered |
| `system.notice` | `{ "level": "info" \| "warning" \| "error", "code": string, "message": string }` | Non-fatal user-facing status/toast |
| `system.suspending` | `{ "reason": "idle" \| "shutdown" }` | Intentional daemon exit; QML must NOT auto-reconnect |
