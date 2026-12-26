# Omarchy Spotify

**Spotify in Quickshell—not Chromium.**

Omarchy Spotify brings the Spotify experience you already know into a fast,
beautiful Omarchy plugin. It uses **0 MB of RAM while idle** (socket-activated
on demand) and about **22 MB while browsing** (with local audio playback
isolated into a separate worker that stops when idle) instead of roughly
**950 MB** for the Spotify desktop client, follows your active Omarchy theme,
and keeps your music close with an integrated mini player.

Pair it with **Omasing** and lyrics for the song you are playing are fetched
for you, ready when you want them.

## Install

```bash
omarchy plugin add https://github.com/stappmus/Omarchy-Spotify.git --enable
```

Requires Omarchy 4 and a personal Spotify Premium account.

## Why you will love it

- **Lightweight by design.** Enjoy your music without keeping a browser-sized
  desktop client running.
- **Made for Omarchy.** Every color follows your current theme automatically,
  including light themes.
- **Always within reach.** Play, pause, skip, seek, change volume, or open
  lyrics from the mini player in your bar. Your last song stays loaded, so
  Play picks up where you left off even after the player has gone idle.
- **Your full music library.** Search Spotify, browse artists and albums,
  manage playlists and the queue, and move playback between Spotify Connect
  devices.
- **Lyrics with Omasing.** Open the current song in Omasing and let it find the
  right lyrics and playback position automatically.

## Familiar from the first click

The layout is inspired by the Spotify client, so there is almost nothing new
to learn. Your library and playlists live in the sidebar, search stays at the
top, the player stays at the bottom, and artist and album names take you
straight to their pages.

Prefer to keep your hands on the keyboard? The whole app is designed for that
too.

| Shortcut | What it does |
| --- | --- |
| `Ctrl+F` or `/` | Search all of Spotify |
| `Ctrl+F` or `/` again | Toggle current area / all of Spotify |
| `Tab` / `F6` | Move between sidebar, search, the song list, and the player |
| `Arrow keys` | Move to a control; Enter activates |
| `C` | Row actions; arrows or Enter choose |
| `Space` | Play or pause |
| `Ctrl+Left` / `Ctrl+Right` | Previous or next song |
| `Shift+Left` / `Shift+Right` | Seek 10 seconds |
| `Ctrl+Up` / `Ctrl+Down` | Change volume |
| `M` | Mute or restore volume |
| `Ctrl+Shift+A` | Open the current song's artist |
| `Ctrl+Shift+B` | Open the current song's album |
| `Ctrl+/` | See every keyboard shortcut |
| `Ctrl+H` | Hide visible shortcut hints |

The first shortcut, Tab, or opening the player from the keyboard lights
matching controls with the next key. Hold Ctrl, Shift, or Alt to see those
chords; the matching hints remain until you release the held modifiers. While
hints are visible, the header keeps a **Ctrl+H · Hide hints** action in reach.
It turns hints off until you enable them again in Settings.

![Shortcut hints guiding focus down the Recently played song list](docs/media/shortcut-hints.gif)

The mini-player takes keyboard focus when it is opened from a shortcut. Use
`Tab` or the arrow keys to select every control, `Enter` to activate buttons,
left/right to adjust a selected slider, and `Esc` to close. The playback
shortcuts above work there too; `Ctrl+S` toggles shuffle, `Ctrl+R` cycles
repeat, `Ctrl+Shift+L` opens lyrics, `Ctrl+Shift+A` and `Ctrl+Shift+B` open the
current artist or album in the full player, and `O` expands the full player.

## See it in action

### Your playlists, instantly familiar

Everything is where you expect it to be—just faster, lighter, and dressed in
your Omarchy theme.

![Vietnam War Music playlist in Omarchy Spotify](docs/screenshots/vietnam-war-playlist.png)

### Everything from an artist, in one view

Top albums and EPs sit beside the artist's ten biggest songs, with their
**This Is** playlist and full catalog only a search away.

![Red Hot Chili Peppers artist page with Under the Bridge playing](docs/screenshots/red-hot-chili-peppers-under-the-bridge.png)

### Lyrics, already matched to the song

One click sends the current track to Omasing, where the lyrics are fetched and
lined up with your playback position—ready to auto-scroll as you listen.

![Omarchy Spotify beside Omasing lyrics for Under the Bridge](docs/screenshots/omasing-lyrics-under-the-bridge.png)

### A mini player that belongs in your desktop

The essentials are always one click away, without reopening the full app.

![Omarchy Spotify mini player playing Under the Bridge](docs/screenshots/mini-player-under-the-bridge.png)

## Set it up

To replace Omarchy's existing **Super+Shift+M · Music** binding, add this to
`~/.config/hypr/bindings.lua`:

```lua
  hl.unbind("SUPER + SHIFT + M") -- previously: Music
  o.bind("SUPER + SHIFT + M", "Omarchy Spotify",
    "omarchy shell -q quickshell.spotify.player togglePlayer")
```

Run `hyprctl reload` and check `hyprctl configerrors` after saving. Until the
binding is replaced, Omarchy's stock Music binding stays active and the
Settings choice below has no effect on the shortcut.

In Omarchy Spotify's Settings, choose whether that shortcut launches Omarchy's
Music app, toggles the full player, or toggles the mini-player. Separate
bindings can call `toggleMiniPlayer` or `toggleFullPlayer` on the same
`quickshell.spotify.player` target.

To hide the Spotify icon and track information, turn off **Show Spotify in bar**
in the player’s Settings. Restore it there or run
`omarchy bar set quickshell.spotify showBarWidget On`.

Raise or lower Spotify volume from a keybinding without opening the player:

```bash
omarchy shell -q quickshell.spotify.player volumeUp
omarchy shell -q quickshell.spotify.player volumeDown
```

Each step is 5%, the same as Ctrl+Up / Ctrl+Down. This changes Spotify's own
volume, including speakers, not the computer's output level.

Click the Spotify icon on the left side of the bar. If the native backend is
not installed or needs an update for a new release, click **Set up & continue**
(or **Update & continue**) right inside the player. You can also run the
installer directly from a terminal:

```bash
bash "$HOME/.config/omarchy/plugins/quickshell.spotify/packaging/scripts/runtime.sh" install
```

Then choose **Log in with Spotify** to finish sign-in in your browser. You can
move the widget later with Omarchy's bar controls.

The installer first tries to download the exact-tag attested prebuilt binary
for `x86_64` or `aarch64` from GitHub Releases (verifying its SHA-256 checksum
and Sigstore build provenance via `gh attestation verify` against the release
workflow and commit digest) and falls back automatically to a locked local
Cargo build when offline, unverified, or modified. It installs the
`omarchy-spotify.socket` and `omarchy-spotify.service` user units (and cleans
up legacy v1 `omarchy-spotifyd.service` units on upgrade) so the daemon starts
on demand and suspends back to 0 MB when idle. External build/runtime
dependencies are `libpulse`, `openssl`, `pkg-config`, Cargo/Rust (for source
fallback), and optionally `avahi` + `python3` for LAN/Sonos speaker discovery
and activation.

## Log in with Spotify

Choose **Log in with Spotify**, approve the pairing prompt on Spotify's website,
and return to the player. If Spotify asks for a code, it is shown in the player.
The same login connects your library, search and local playback, and is remembered
across restarts. Spotify Premium is required. No Developer app, client ID, client
secret or callback URL needs to be configured.

The native login and browsing implementation is built from this repository into
our playback backend. It does not run spotatui or depend on its releases or a
third-party proxy. It uses Spotify's unofficial native interfaces, which may need
maintenance when Spotify changes them. Existing playback credentials are reused;
old Web API keyring entries are left untouched.

Account-wide listening history/top rankings, related artists and audiobooks are
not currently implemented in the native backend. Unsupported requests return an
explicit error rather than pretending the account has no items.

After upgrading, restart the Omarchy shell so retained plugin services load the
new code.

## Remove it completely

Run the bundled uninstaller from outside the plugin directory:

```bash
cd "$HOME" && bash "$HOME/.config/omarchy/plugins/quickshell.spotify/packaging/scripts/uninstall.sh"
omarchy plugin disable quickshell.spotify 2>/dev/null || true
omarchy plugin remove quickshell.spotify --yes
omarchy restart shell
```

It stops the user socket and service, removes the installed binary, LAN helper,
systemd user units, runtime sockets, caches, and plugin-owned state. Unrelated
software such as Omasing or `spotifyd` is left untouched.

Very old installation instructions may also have added a custom Hyprland
shortcut. The uninstaller reports any such references without rewriting your
personal configuration. Check both the live config and, when applicable, its
chezmoi source:

```bash
rg -n 'quickshell\.spotify|Omarchy Spotify' \
  "$HOME/.config/hypr" "$HOME/.local/share/chezmoi" 2>/dev/null
```

Remove only the matching custom lines, apply the dotfiles change, and run
`hyprctl reload`. Omarchy's stock **Super+Shift+M** Music shortcut will then be
used again.

## More music, less app

- Discover Weekly, Release Radar, Daily Mixes, daylist, and more in **Discover**.
- Browse Liked Songs, saved albums, followed artists, podcasts, and books.
- Create playlists, add songs, reorder tracks, and turn followed playlists
  into your own editable copies when Spotify makes their contents available.
- Build a queue, start track radio, use shuffle and repeat, or set a sleep timer.
- Listen on this computer or switch to another Spotify Connect speaker or player.
- Choose the mini-player or full player independently for the bar icon and
  keyboard shortcut, use optional spinning vinyl artwork in the mini-player,
  show the title, artist, or both, and softly scroll overflowing text at an
  adjustable speed.
- Choose up to 320 kbps for local playback.

Your Spotify password is entered only on Spotify's own page. Omarchy Spotify
stores your reusable session privately (`0600`) under
`$XDG_STATE_HOME/omarchy-spotify/credentials.json` and clears it when you log
out.

Want the details? Read the [Protocol v2 contract](docs/protocol-v2.md) or the
[technical notes](docs/TECHNICAL.md).

Omarchy Spotify is an independent project and is not affiliated with Spotify.
Spotify is a trademark of Spotify AB.

Licensed under the [MIT License](LICENSE).
