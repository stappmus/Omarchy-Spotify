# Changelog

## 2.1.6 (2026-12-25)

- Fix the in-app backend update flow leaving the client permanently disconnected
  after `runtime.sh install`: `BackendSocket.disconnectSocket()` now calls
  `protocol.closed()` when tearing down the old socket, and `wake()` verifies
  the live socket state before returning early so the plugin reconnects
  immediately to the updated daemon.

## 2.1.5 (2026-12-24)

- Replace `avahi-browse --terminate` in `spotify-connect-device.py` with a
  bounded 2.5 s live mDNS browse window so sleeping LAN Spotify Connect
  speakers (such as JBL soundbars) are reliably discovered even on a cold
  Avahi cache.
- Trigger a silent, deduplicated LAN speaker discovery automatically when
  opening or refreshing the Devices popup.
- Decode `DeviceInfo.selected_alias_id` and `DeviceInfo.device_aliases`
  (`map<uint32, DeviceAlias>`) in the native Connect protobuf layer and fall
  back to LAN friendly names when a receiver reports its raw device ID as
  `DeviceInfo.name`.

## 2.1.4 (2026-12-23)

- Match Spotify's exact AP keepalive cadence (`Ping` -> wait 60s -> `Pong` ->
  `PongAck` -> wait 60s -> `Ping`) instead of replying immediately at `0s`,
  preventing 2-minute idle-socket resets (`Connection reset by peer`) by
  Spotify edge servers / NAT gateways.
- Quietly retire the idle local receiver to `Stopped` (with no error banner)
  when an AP disconnect occurs while a remote device is active, prevent local
  receiver errors from leaking onto remote playback snapshots, and clear
  transient `worker_disconnected` state immediately when transparent AP
  reconnect succeeds.

## 2.1.3 (2026-12-23)

- Unify `ConnectObserver` onto a single shared `SpotifySession::observer()` so
  transferring from the local receiver to Chromecast / Google TV / Connect
  devices always sees the live active device instead of an empty second
  observer.
- Broadcast authoritative `Cluster` snapshots returned by `put_player_state`
  into the shared dealer stream, populate non-empty `context_uri`/`context_url`,
  `queue_revision`, and `is_buffering` on local `PlayerState`, and refresh
  `started_playing_at` whenever local playback reactivates so bidirectional
  transfers (local → remote and remote → local) settle cleanly.
- Add automatic Zeroconf LAN-activation fallback when a remote Connect device
  on the local network refuses an initial transfer.

## 2.1.2 (2026-12-23)

- Clear stale `has_loaded_media` state on receiver `Error` and `Recovering`
  transitions while keeping `resume_preview` intact, so clicking Play/Resume
  after a Spotify AP reset seamlessly resumes the paused track at its saved
  position instead of sending a no-op `Play` to a fresh receiver.
- Ensure `ensure_local_worker_started` revalidates/reconnects the Spotify AP
  session before starting a recovered local receiver, and clear transient
  `worker_disconnected` banners once recovery succeeds.

## 2.1.1 (2026-12-23)

- Transparently reconnect closed or idle-expired Spotify AP sessions in
  `require_session` and the background Connect observer using stored
  credentials while preserving `account_gen`, eliminating spurious
  `"Log in to Spotify first."` errors after sleep, idle periods, or network
  changes.
- Watch AP close events directly in both the Connect observer and local audio
  receiver, and log AP disconnects at `info` level for diagnostics.
- Notify dropped deferred RPC callbacks in `Service.qml` on daemon suspend or
  reset so `BrowserModel` can never stay stuck on `"Loading…"`.

## 2.1.0 (2026-12-23)

- Replace all `librespot` and `protobuf` v3 dependencies with a self-contained
  native Spotify Rust crate (`spotify-native`), cutting 100 crates from
  `Cargo.lock` and shrinking the release binary by ~37%.
- Unify browsing, Connect observation, and local playback onto a single
  `NativeSession` (one AP connection, one Dealer WebSocket, zero subprocesses),
  with in-process Premium verification, split reader/writer Shannon framing,
  and AP/Dealer liveness timeouts with automatic reconnect.
- Upgrade local audio playback with sparse `RangeMap` progressive CDN
  streaming and parallel on-demand Range fetching for fast start/seeking,
  1 GiB `0700`/`0600` encrypted disk cache, 80 ms PipeWire/PulseAudio buffer
  with clickless fade-out drains on pause/stop/seek, latency-compensated
  progress, per-sample volume ramping, and debounced Connect `PutState`
  publishing.
- Restore v1's 4× wheel scroll speed (`FastScrollHandler.qml`) across browse,
  player, mini-player, settings, and shortcut help lists while preserving
  native trackpad pixel scrolling.

## 2.0.2 (2026-12-22)

- Stop systemd user units individually in `packaging/scripts/runtime.sh` and
  `packaging/scripts/uninstall.sh` so a missing legacy `omarchy-spotifyd.service`
  unit cannot prevent `omarchy-spotify.socket` and `omarchy-spotify.service`
  from stopping cleanly during upgrades or uninstall.
- Pin `Validate plugin` CI to Omarchy 4.6 (`4d0085be342243ad8c67a902b73c50ffe05d8b87`)
  so `omarchy plugin validate` runs in CI.

## 2.0.1 (2026-12-22)

- Add one-click **Set up & continue** / **Update & continue** directly in the
  mini-player, full player, and Settings so first-time installs, v1-to-v2
  upgrades, and future backend updates no longer require manually running a
  terminal command.
- Download attested prebuilt GitHub Release binaries (`x86_64` and `aarch64`)
  in `packaging/scripts/runtime.sh install` after verifying SHA-256 checksums
  and GitHub build provenance (`gh attestation verify` bound to the release tag,
  workflow identity, commit digest, and GitHub-hosted runners), falling back
  automatically to a locked local Cargo build whenever an attested release is
  unavailable or local backend sources differ.
- Automatically stop and remove legacy v1 `omarchy-spotifyd.service` units and
  lingering session workers during runtime installation, and detect running
  backend version mismatches against `manifest.json` in both `runtime.sh check`
  and the live UI.

## 2.0.0 (2026-12-22)

- Rebuild the native backend as a three-crate Rust workspace (`spotify-core`,
  `spotify-providers`, `spotify-daemon`) speaking versioned NDJSON Protocol v2
  over a private same-UID Unix socket (`SO_PEERCRED` verified, 1 MiB bounded
  framing).
- Add systemd user socket activation (`omarchy-spotify.socket` and
  `omarchy-spotify.service`) with Automatic observation mode by default: zero
  idle background processes when closed and not playing, waking automatically
  on interaction (~22 MiB RAM while connected and browsing).
- Isolate local PulseAudio/PipeWire decoding into a separate same-binary
  `audio-worker` child process spawned only during local playback, reclaiming
  100% of decoder and audio memory on stop or idle sleep.
- Isolate Spotify Premium entitlement verification in a short-lived
  `auth-probe` child process so non-Premium accounts never terminate the main
  daemon, and distinguish offline/delayed entitlement checks from confirmed
  non-Premium accounts.
- Replace playback and device polling with push-driven Spotify Connect dealer
  updates and an authoritative `PlaybackCoordinator` publishing per-action
  capabilities (`local`, `lan`, `connect`, `unavailable`) and staged transfer
  progress.
- Add a single `0600` XDG state credential vault (`O_NOFOLLOW` + `fstat`
  verified) with automatic one-time migration from v1.1 credentials, removing
  legacy `spotifyd` fallback and Developer-app OAuth PKCE code.
- Harden LAN/Sonos activation and control: pass credentials strictly over
  private stdin JSON, remove plaintext bearer-token LAN fallback, run Sonos
  UPnP commands through per-device actor queues, fix seek units to seconds, and
  support all six Sonos play modes including `SHUFFLE_REPEAT_ONE`.
- Rebuild the QML UI modularly (~3,700 LOC) using native Omarchy shell controls
  (`Ui.ToggleSwitch`, `Ui.Dropdown`, `Ui.TextField`) and theme tokens, with a
  unified `ActionRegistry`, `--mock` daemon mode, and 58 automated Rust + Qt
  Quick tests.

## 1.1.0 (2026-11-13)

- Replace mandatory personal Developer apps and separate playback grants with
  one browser pairing login, remembered across restarts.
- Implement device authorization and native Spotify protocol requests in this
  repository, using the existing pinned playback library. No spotatui package,
  executable, service or release is required.
- Connect library, search, catalogues, playlists and Connect controls to the same
  reusable session as local playback. Preserve old Web API keyring entries.
- Cancel obsolete requests, discard account caches on sign-in changes and send
  playlist writes once. Include nested backend sources in release verification.
- Remove developer-app setup fields and require the native backend during setup.
- Account-wide listening history/top rankings, related artists and audiobooks
  remain unavailable with native sign-in; document these gaps explicitly.


## 1.0.4 (2026-11-13)

- Restore third-party plugin paths and settings, including Omarchy 4.5 bar
  sections, and ignore empty settings pushes from new monitor widgets.
- Restore saved account sessions after settings load. Require a personal
  Spotify Developer app instead of the unavailable borrowed client identity.
- Bind Web API and speaker OAuth callback listeners before opening a browser;
  report occupied ports explicitly. Native playback port 8000 is unchanged.
- Qualify Omarchy theme colors to avoid the Qt 6.12 Color type collision.
- Restore mini-player keyboard toggles through the public bar API and guard
  service teardown callbacks.
- Read Omasing installation/enabled state through the public JSON plugin list.
- Preserve array-like collection playback, queue busy Sonos controls, round-trip
  all six play modes and reject stale discovery volume observations.
- Poll remote playback every 15 seconds with a coalesced command follow-up.
- Distinguish rejected release artifacts from unavailable downloads without
  weakening attestation checks or the locked-source fallback.

Thanks to the contributors of #75, #78, #79, #81, #86, #104, #105, #113,
#116, #119, #122 and #124, and everyone who supplied reproductions. These
changes integrate or adapt their proposals; overlapping directory PRs are
superseded by the shared fix.


- Start `Ctrl+F` and `/` searches across Spotify; press again to search the
  current area.
- Cancel obsolete search pages, reuse pending searches and cached categories,
  and show queued, authorization, fetching, and cooldown progress.
- Bound stalled API and token requests. Keep a private-query-free diagnostic
  history and distinguish exhausted developer quota from temporary throttling.
- Isolate personal OAuth identities and reject invalid client IDs visibly.
- Preserve manual pagination beyond 200 items. Collection filters scan five
  pages at a time with partial-result status and Continue/Cancel controls.
- Browse artist releases by artist ID and keep compact-row Save discoverable.
- Route global player shortcuts through one shared owner to the focused monitor.
- Limit backend restart loops, report safe startup failures, and provide an
  explicit local Stop action that is respected when reopening the panel.
- Add pinned validation CI and real Quickshell authorization and app smoke tests.

- Add a "Show artwork" setting (On by default). When off, album and playlist
  covers are never downloaded and the app becomes text-only: artwork tiles are
  removed entirely and their space is given to titles and controls across the
  mini-player, now-playing card, lists, and detail pages. Lyrics plugins keep
  receiving cover URLs.

- Keep the full player loaded between opens. Omarchy otherwise compiles and
  builds the whole panel on every open, so the first open took about 1.3 s and
  later ones about 160 ms; with the panel kept loaded an open takes under
  10 ms, for about 18 MB of extra shell memory.

- Keep popups drawn inside the player (keyboard shortcuts help, menus, and
  pickers) readable on translucent themes. They reuse the theme's popup
  colour, which glass-style themes set to a low alpha meant for blurred
  standalone windows; inside the panel there is no blur behind them, so the
  alpha is now floored at 0.96 while the hue is kept.
- Keep nearby Spotify Connect speakers, including Sonos, when Avahi takes
  longer than a few seconds to finish resolving every service. Discovery now
  uses the records already printed, accepts IPv4 addresses even when Avahi
  labels the browse result as IPv6, and waits up to 8 seconds.
- Retry failed remote artwork downloads with bounded exponential backoff, so
  covers recover after the network reconnects instead of remaining placeholders
  until their source changes.
- Add a "Fixed bar width" bar setting. When on, the bar label always reserves
  the configured maximum width while a track is shown, so the widget and the
  widgets laid out after it no longer shift when the song title length
  changes. Off by default; unavailable while the width is unlimited.
- Keep the last played song loaded while nothing is playing, the way the
  desktop app's footer does. The bar popup and player show it in place of
  "Nothing playing", and Play continues inside the playlist or album it came
  from, starting the local receiver first when it has idled out. Seek, skip,
  shuffle, and repeat stay disabled until something is actually loaded.
- Apply volume while the volume slider is dragged, in both the bar popup and the
  player, instead of waiting for the mouse release. Commands are coalesced per
  backend: 80 ms for local spotifyd, 250 ms for Spotify Connect devices so the
  Web API is not rate limited, and 120 ms retries for a Sonos whose helper is
  still busy, so the released position is always the volume that lands. Playback
  state is refetched once the drag settles rather than after every command.
- Remember the pre-mute level when the bar popup volume slider is used, so `M`
  restores the dragged volume.
- Keep paused media advertised and resumable after the player closes. Paused
  title and artist text remains visible by default and can be hidden in the
  bar settings without stopping the session.
- Follow the displayed playlist or album order when a list is sorted or
  filtered, including row, context-menu, and playlist-level Play actions.
  Original views keep Spotify's native context playback; longer custom orders
  explain Spotify's 100-item request limit.
- Restore the selected playlist, every explicitly loaded page, and its scroll
  position after the panel or shell is reopened.
- Accept the version tag's attested playback backend when newer commits change
  only the UI or documentation, while still falling back to a locked source
  build whenever the backend inputs differ from that tag.

## 1.0.3 — 2026-08-26

- Download playback backends only from an exact-tag GitHub release whose raw
  executable has build provenance for the checked-out source commit. Verify
  its checksum, workflow identity, source ref and digest, and GitHub-hosted
  runner before installation; otherwise build the locked Rust source locally
  or use the packaged spotifyd fallback.
- Replace stale or modified installed playback backends when their recorded
  source or binary checksum changes, and refresh changed user units on plugin
  startup. Stop committing opaque ELF executables to the plugin repository.

- Hide the track title and artist from the bar while playback is paused, leaving
  only the Spotify icon visible.

- Add an optional spinning vinyl-record style to the mini-player. The default
  remains the original rectangular artwork.
- Reconnect a closed librespot session inside the existing backend process, so
  transient Spotify connection closures no longer tear down the local socket
  and MPRIS player. Fall back to the supervised restart after five reconnects
  in ten minutes.

- Stop on an explicit Spotify audio-key rejection instead of rapidly skipping
  through the queue and triggering rate limits, and explain in the bar and
  player that another Spotify Connect device is required.

- Store player restore state and search history in `$XDG_STATE_HOME`
  instead of Omarchy's `shell.json`, migrating leftover plugin settings once
  so a dotfiles repo can keep config without session leftovers.

- Change Spotify volume from a keybinding with `volumeUp` and `volumeDown` on
  `quickshell.spotify.player`, 5% per call, without opening the player. The
  commands return `unavailable` when volume cannot be changed.

- Start and keep the laptop's Spotify Connect receiver registered whenever the
  full player or mini-player is open; apply the idle shutdown timeout only after
  every player surface closes.
- Store local-playback authorization in durable XDG state instead of disposable
  cache storage, with automatic fallback migration for existing credentials.
- Build the playback-credential check command only after the plugin directory is
  known, so a shell/plugin reload cannot falsely request authorization again.

- Keep Ctrl+Up / Ctrl+Down volume steps on the last requested level until
  the player acknowledges them, and send at most one volume command every
  80 ms, so holding the shortcut no longer stutters or skips.
- Wait 600 ms after the last search keystroke before calling Spotify, cancel
  in-flight results while typing, and keep the search field’s text independent
  of result rendering so the caret does not hitch.

- Use the Omarchy theme muted color for captions, timestamps, and inactive
  icons, so light themes keep secondary text quiet.
- Color like/heart controls with the theme urgent red.
- Tab or F6 moves a visible cursor between the sidebar, search, the song
  list, and the player. The Tab overlay always marks that next stop, even
  on Play, Search, or a neighbor that also has an arrow. On a playlist,
  Tab lands on the visible songs, not the current track; the next Tab
  leaves that list. Tab leaves the search field and skips the In-area
  toggle (use Ctrl+F or / for that), then moves to the Songs/Artists
  filters and the results. On an artist page, Tab moves from albums into the Top 10 songs.
  Arrow keys choose a control or neighboring row, Enter activates the
  highlighted control (sort cycles the order; library chips change the
  filter), and C opens row actions. Inside that menu, arrows or Enter
  choose an action; j and k also move, without their own hints. Tab overlays only
  appear after shortcut mode is latched.
- Use `Ctrl+F` or `/` to search, and press either again to move between the
  current area and all of Spotify. Escape leaves search, including in-area
  filters, instead of staying in the field.
- After the first shortcut, matching controls glow in the theme accent and
  show the next key to press. Hold Ctrl, Shift, or Alt to see those chords;
  hints require an exact modifier match, so Ctrl+Shift only shows shortcuts
  that actually use Ctrl+Shift. A visible `Ctrl+H · Hide hints` action in
  the player header turns the overlay off until Shortcut hints is enabled
  again in Settings.
- Open the playing song's artist with `Ctrl+Shift+A` and its album with
  `Ctrl+Shift+B` from the full player or mini-player. Shortcut hints sit in
  a reserved slot beside the truncated names. Hold Ctrl+Shift to see A and B;
  those modifier hints remain visible across repeated chords until the
  corresponding modifier is actually released.
- Open actions for the selected or playing song with `C`, or the ⋮
  control beside the like button. Right-click the now-playing block too.
- Fade overflowing bar text only while it is scrolling, so a still label stays
  fully opaque.
- Size the bar track label from the painted text so a fitting title keeps its
  last letter instead of clipping a few pixels short.
- Choose a 160–560 px maximum width for the bar track label, or let it grow
  without a limit.
- Finish installing Omasing after the shell reloads. Adding the plugin writes
  into the plugin directory, which used to kill the installer before the
  lyrics widget could be enabled.

- Recreate the local playback socket after a failed first connect, so a
  fresh install does not wait on Spotify's Web API to start a track.
- Say when a track starts through Spotify because the local socket was
  not ready.
- Retry Spotify 429 responses after Retry-After, keep at most two API
  calls in flight, and send one at a time after a rate limit so a
  1-second cooldown does not fail the page.
- Explain empty playlists when Spotify withholds tracks or the list
  failed to load.
- Continue playlist pagination past 200 songs instead of treating the shared
  collection cache limit as the end of the playlist.
- Offer both newest-first and oldest-first date sorting, with undated items
  kept at the end in either direction.

- Open the first-run setup from the mini-player, show login progress and
  errors there, and let you cancel a stuck browser approval.
- Unlock browsing after the Spotify account connects, instead of waiting for
  local playback approval, and keep playback setup in the background.
- Play on this computer through the backend socket instead of waiting for
  Spotify to list the device. The Web API remains the fallback.
- Apply Settings immediately, hide search on the Settings page, and rename
  the keyboard-shortcut default to Omarchy Music app.
- Poll remote playback only when a speaker is active or the target is unknown,
  and start the local receiver only when you play here, choose this computer,
  or keep it available with 0 idle minutes.
- Reuse the last local speaker discovery for Sonos controls instead of
  browsing the LAN for every volume or seek command.
- Show where music is playing in the full player, humanize repeat and sleep
  labels, add lyrics shortcut parity, and fill empty queue, devices, and
  search states.
- Escape leaves Settings or Devices and returns to the last real page,
  skipping those menus in the back path, so closing the window still takes
  two Esc presses after you are back on a normal page.

- Build the plugin-owned backend's Cargo artifacts in
  `$XDG_CACHE_HOME/omarchy-spotify/target` instead of the plugin directory.
  Omarchy hot-reloads a plugin whenever any file inside it changes, so the old
  in-place `backend/target/` triggered a reload loop that killed the first-run
  setup build and restarted the bar before the backend could be installed.
- Drop a stale `tests/test-scripts.sh` assertion that expected the spotifyd
  fallback unit to carry the plugin backend's `TOKIO_WORKER_THREADS` setting.
- Replace the spotifyd runtime with a plugin-owned Rust backend that embeds a
  commit-pinned librespot engine, exports MPRIS, and exposes a versioned private
  Unix-socket API. Keep the existing spotifyd unit as a reversible fallback.
- Preserve the 1 GB audio cache and existing playback credential, and move
  local playback authorization into the plugin backend.
- Smooth manual song changes inside the pinned playback engine with the
  endpoint-continuous 20 ms ramp proposed upstream, while retaining natural
  gapless transitions.
- Cut the playback backend to a current-thread control runtime plus two tested
  player workers, publish position at the UI's one-second cadence, and suppress
  duplicate state, unused queue, and heuristic seek events. Bound local command
  buffering so a misbehaving client cannot grow backend memory without limit,
  and give each MPRIS process a collision-safe instance name.
- Link only the required librespot crates and tighten the release profile. The
  resulting backend is 9.12 MiB on the reference host, with a live playback
  median of 16.77 MiB PSS / 26.09 MiB RSS.
- Keep remote seek and volume sliders at their requested values while Spotify
  acknowledges the command, and prevent stale device-list volume data from
  snapping an active speaker's slider back.
- Launch playback-runtime checks only after the plugin directory is available,
  preventing an already-connected account from reopening on the setup screen
  after a full Quickshell restart.
- Add a configurable Omarchy Spotify keyboard action that cycles between the
  original Omarchy music launcher, full player, and mini-player, including
  explicit IPC actions for each Spotify surface.
- Give the mini-player keyboard focus, visible control selection, and complete
  keyboard operation for playback, seeking, volume, likes, lyrics, and opening
  the full player.
- Connect JBL access-token speakers such as Bar 800 by sending the streaming
  token directly. Spotify's device-auth mint is now only a fallback, because a
  non-JSON reply was aborting activation before the speaker was contacted.

## 1.0.2 — 2026-08-15

### Features

- Like or remove the currently playing song from Liked Songs directly beside
  its title in both the full player and the bar mini-player.
- Always open the mini-player on a normal bar-icon click, including while a
  refreshed shell is restoring Spotify state, with a preference to open the
  full player directly instead.
- Independently show the artist or song title in the bar, scroll long bar text
  so the complete label remains readable, and adjust its speed from 0.25× to
  3×. Scrolling turns off automatically when both text fields are hidden, and
  stopping it restores the label to its starting position.
- Replace separate Spotify, artist, and collection search fields with one
  context-aware search bar throughout the app. The checked **In …** control
  filters the open area and can be unchecked to search all of Spotify.
- Add Spotify-style shortcuts for search, navigation, playback, seeking,
  shuffle, repeat, mute, and volume, plus shortcut hints on matching controls.
- Add a themed, scrollable keyboard-shortcut reference with `Ctrl+/`; playback
  shortcuts automatically pause while typing in a text field.
- Open artists directly from every artist label, including individual artists
  on collaborations, album headers, media rows, and both players.
- Open the current song directly in Omasing Lyrics from either player, passing
  the exact recording metadata and playback position so lyrics can load without
  another search and open near the current line.
- Ask before installing and enabling Omasing when the optional lyrics plugin is
  missing, with progress, retryable errors, and an explicit unsandboxed-plugin
  notice.
- Move playlist creation into a focused popup opened by the **+** beside
  Playlists in the sidebar.
- Rearrange songs in owned playlists by dragging their cards while using the
  original playlist order, with edge auto-scroll and immediate feedback while
  Spotify saves the new order.
- Give artist-scoped searches a dedicated responsive results page for songs,
  albums, and playlists, hiding empty categories instead of retaining the
  artist-home layout.

### Refinements

- Fade overflowing bar text at its viewport edges, organize preferences into
  clearer groups, hide completed playback setup, and place new installations
  in the left bar section by default.
- Streamline the sidebar by removing the redundant Search and Devices entries.
  Search is available from the shared header, while Devices remains beside the
  volume slider and is also available through `Alt+Shift+D`.
- Make Escape dismiss popups and clear search first, then use a theme-colored
  close-button warning before a second Escape closes the window.
- Preserve universal-search results and their underlying page when opening an
  item and going Back, and prevent an old query from covering Settings or a
  newly selected page.
- Release keyboard focus from search as soon as a selected song starts playing,
  so playback shortcuts work immediately.
- Keep this computer available in Spotify Connect while the mini player or full
  app is open, waking local playback and refreshing its device registration when
  either surface appears.
- Automatically select this computer when it is already the active player and
  no device was selected, while continuing to preserve an active remote target.
- Keep podcast, show, and audiobook subtitles as plain text instead of treating
  them as artist links.
- Move an already-open full player to the current workspace when opening it
  from the mini player, without requiring a second click.
- Polish the shortcut reference with theme-native borders, enough room for its
  scrollbar, and stable section sizing without layout-binding warnings.
- Collapse a song row's secondary actions behind an expand button whenever
  showing them would truncate its title.

## 1.0.1 — 2026-08-13

- Use Omarchy Spotify consistently as the product name.
- Document the user-initiated, narrowly scoped playback setup and its exact
  privileged package-install command.

- Show active playback from remote Spotify Connect devices, including Sonos
  players omitted from Spotify's available-device response or reported without
  a device id.
- Activate Sonos and other authorization-code receivers with their advertised
  OAuth flow instead of sending an incompatible reusable-credential blob.
- Mark restricted active devices clearly and avoid sending controls that the
  Spotify Web API will reject.
- Keep new song selections on the currently active Spotify Connect device,
  falling back to this computer only when no device is active.
- Control locally discovered Sonos playback, seeking, modes, and volume over
  its fixed LAN endpoints when Spotify marks the device restricted.
- Keep the remote volume slider visible when Spotify omits its nullable volume
  reading, including an authoritative local volume read for Sonos.
- Reconnect to a previously authorized Sonos by waking its retained session,
  with transient receiver retries and OAuth activation as fallback.
- Show locally advertised aliases for active speakers whose Spotify API name is
  only an opaque device id, and honor JBL-style access-token activation.

## 1.0.0 — 2026-08-12

First public release for Omarchy 4.

- Full Spotify home, search, library, playlist, queue, and detail views.
- Artist pages with Spotify's **This Is** playlist directly above releases,
  a full top 10 songs loaded across Spotify result pages, and artist-specific
  search.
- Dedicated Discover tab for official personal mixes and fresh Spotify playlists.
- Local on-demand playback plus Spotify Connect device switching.
- Guided first-run setup and browser sign-in from one user-facing flow.
- Playlist editing, track radio, saved items, recent searches, and sleep timers.
- One-click song-to-playlist picking and safe conversion of followed playlists.
- Playlist menus fit long actions cleanly; unused playlist pinning was removed.
- Escape/focus-loss menu dismissal and context-menu-only library removal.
- Very high (320 kbps) audio quality by default.
- Device-name changes update the Devices view immediately without losing the
  local playback target.
- Track artist and album labels stay together and truncate cleanly on artist pages.
- Theme-native bar popup and full app with compact tiled-window navigation.
- Keyring-backed sessions, PKCE sign-in, credential redaction, and loopback-only callbacks.
- Offline QML and script tests plus documented resource benchmarks.
