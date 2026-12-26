import QtQuick
import Quickshell
import Quickshell.Hyprland
import Quickshell.Io
import qs.Commons as Commons
import "qml/core"
import "qml/core/Format.js" as F

Item {
    id: root
    visible: false
    property var shell: null
    property var manifest: null
    property var pluginRegistry: null
    readonly property string pluginId: "quickshell.spotify"
    readonly property alias backend: transport
    readonly property var client: transport.client
    readonly property bool ready: client.ready
    readonly property bool signedIn: ready && auth.status === "connected"
    readonly property bool playing: ready && playback.status === "playing"
    readonly property bool artwork: settings.showArtwork !== "Off"
    readonly property bool showLyrics: settings.showLyrics !== "Off"
    readonly property var now: playback.item || playback.resume_preview || hint.resume_preview || ({})
    readonly property string nowUri: now.uri || ""
    readonly property var pending: playback.pending_operation || ({})
    readonly property var alternateDevice: devices.find(d => !d.is_active && !d.is_local
        && d.reachability === "online" && d.capabilities && d.capabilities.transfer === "connect")
    readonly property string deviceLabel: pending.target_device_name
        ? t("transferring").arg(pending.target_device_name) + (pending.stage ? " · " + pending.stage : "")
        : playback.active_device_name || t("devices")
    property var hint: ({})
    property var settings: ({})
    property var system: ({})
    property var auth: ({})
    property var receiver: ({})
    property var playback: ({})
    property var devices: []
    property var queue: ({})
    property var sleep: ({})
    property var playlists: []
    property var saved: ({})
    property var widgets: []
    property var surfaces: ({})
    property var deferred: []
    property string notice: ""
    property string errorCode: ""
    property string report: ""
    property bool devicePicker: false
    property bool discoveringLan: false
    property bool loginBusy: false
    property bool editingPlaylist: false
    signal collectionChanged(string playlistId)
    signal accountReset()
    signal resynced()

    Commons.Translations { id: strings; directory: Qt.resolvedUrl("i18n") }
    function t(key) { return strings.t(key) }
    function number(value) { return Commons.I18n.formatNumber(value) }

    function tell(message, code) {
        notice = message
        errorCode = code || ""
        if (errorCode || !notice) clearMessage.stop()
        else clearMessage.restart()
    }

    Timer { id: clearMessage; interval: 4500; onTriggered: root.tell("") }

    function problem(code, fallback) {
        return strings.t("error." + code, fallback || t("failed"))
    }

    function fail(error) {
        if (!error || error.code === "cancelled" || error.code === "stale_account") return
        tell(error.uncertain ? t("uncertain") : problem(error.code, error.message), error.code)
        if (error.code === "conflict" || error.uncertain) collectionChanged("")
    }

    function copy(text) {
        Quickshell.clipboardText = text
        tell(t("copied"))
    }

    function copySetupCommand() {
        copy("bash " + Commons.Util.shellQuote(transport.runtime) + " install")
    }

    function installOrUpdateRuntime() {
        tell("")
        transport.installRuntime()
    }

    function checkBackendVersion() {
        let expected = manifest && manifest.version ? String(manifest.version) : ""
        let running = system && system.backend_version ? String(system.backend_version) : ""
        transport.updateAvailable = !!(expected && running && running !== expected)
    }

    function openPairing() {
        if (/^https:\/\/([a-z0-9-]+\.)*spotify\.com\//i.test(auth.pairing_url || ""))
            Qt.openUrlExternally(auth.pairing_url)
        else tell(t("invalidLink"), "invalid_request")
    }

    FileView {
        path: (Quickshell.env("XDG_STATE_HOME") || Quickshell.env("HOME") + "/.local/state")
            + "/omarchy-spotify/bootstrap.json"
        printErrors: false
        onLoaded: {
            if (root.client.seenSnapshot) return
            root.hint = F.bootstrap(text())
            if (root.hint.has_credentials && (root.settings.observationMode
                    ? F.mode(root.settings.observationMode) : root.hint.observation_mode) !== "on_demand")
                transport.wake()
        }
    }

    BackendSocket {
        id: transport
        client.surfacesVisible: Object.keys(root.surfaces).length > 0
        client.devicesVisible: root.devicePicker && client.surfacesVisible
        client.onSurfacesVisibleChanged: {
            client.demand()
            root.checkNowSaved()
        }
        client.onDevicesVisibleChanged: client.demand()
        client.onSnapshot: data => root.acceptSnapshot(data)
        client.onEventReceived: (name, data) => root.applyEvent(name, data)
        client.onFault: code => root.fail({code: code})
        onSetupNeededChanged: {
            if (setupNeeded) {
                root.clearDeferred()
                root.loginBusy = root.editingPlaylist = false
            }
        }
        onInstallFailed: {
            if (!setupNeeded) root.tell(root.t("installFailed"), "install_failed")
        }
    }

    onNowUriChanged: checkNowSaved()
    onSignedInChanged: checkNowSaved()

    function checkNowSaved() {
        if (nowUri) checkSaved([{item: now}])
    }

    function surface(key, shown) {
        let next = Object.assign({}, surfaces)
        if (shown) next[key] = true
        else delete next[key]
        surfaces = next
        if (shown) transport.wake()
    }

    function isAccountScoped(method) {
        return !method.startsWith("system.") && !method.startsWith("auth.")
    }

    function clearDeferred() {
        let dropped = deferred
        deferred = []
        for (let job of dropped)
            if (job.callback) job.callback(null, {code: "cancelled"})
    }

    function flushDeferred() {
        if (!ready || !deferred.length) return
        let pending = deferred
        let keep = []
        deferred = []
        for (let job of pending) {
            if (isAccountScoped(job.method)) {
                if (auth.status === "restoring") {
                    keep.push(job)
                    continue
                }
                if (auth.status !== "connected") {
                    if (job.callback) job.callback(null, {code: "cancelled"})
                    continue
                }
            }
            if (job.gen === undefined || job.gen === auth.account_gen)
                rpc(job.method, job.params, job.callback)
            else if (job.callback)
                job.callback(null, {code: "stale_account"})
        }
        if (keep.length) deferred = keep.concat(deferred)
    }

    function acceptAuth(next) {
        let reset = auth.account_gen !== undefined && (auth.account_gen !== next.account_gen || next.status === "signed_out")
        auth = next
        if (reset) {
            saved = ({})
            playlists = []
            devices = []
            queue = sleep = playback = receiver = ({})
            report = ""
            discoveringLan = false
            tell("")
            accountReset()
        }
        loginBusy = next.status === "pairing" || next.status === "restoring"
        if (next.status !== "restoring") flushDeferred()
    }

    function acceptSnapshot(data) {
        hint = ({})
        system = data.system
        checkBackendVersion()
        acceptAuth(data.auth)
        receiver = data.receiver
        playback = data.playback
        devices = data.devices
        queue = data.queue
        sleep = data.sleep
        playlists = data.sidebar_playlists
        syncConfig()
        resynced()
        flushDeferred()
    }

    function applyEvent(name, data) {
        if (name === "playback.changed" && !data.error_code && errorCode === "audio_key_unavailable"
                && data.status === "playing") tell("")
        switch (name) {
        case "auth.changed": acceptAuth(data); break
        case "playback.changed": playback = data; break
        case "devices.changed": devices = data.devices; break
        case "receiver.changed": receiver = data; break
        case "system.changed": system = data; checkBackendVersion(); break
        case "sleep.changed": sleep = data; break
        case "queue.changed": queue = data; break
        case "library.saved_changed": mergeSaved(data.saved); break
        case "playlists.changed":
            playlists = data.sidebar_playlists
            collectionChanged(data.changed_playlist_id || "")
            break
        case "system.notice": tell(problem(data.code, data.message), data.level === "error" ? data.code : ""); break
        case "system.suspending": clearDeferred(); break
        }
    }

    // A newer event always wins over an earlier observation returned by RPC.
    function rpc(method, params, callback) {
        if (!ready || (auth.status === "restoring" && isAccountScoped(method))) {
            if (deferred.length < 16)
                deferred = deferred.concat([{
                    method: method,
                    params: params,
                    callback: callback,
                    gen: auth.status === "connected" ? auth.account_gen : undefined
                }])
            if (!ready) transport.wake()
            return 0
        }
        let sentAt = client.revision
        let sentGen = auth.account_gen
        return client.request(method, params, function(result, error) {
            if (error && error.code === "stale_account" && root.client.revision === sentAt)
                root.client.sync(false)
            if (error) root.fail(error)
            else {
                if (sentAt === root.client.revision) root.applyResult(method, result)
                else if (method === "queue.get" && result && result.queue && sentGen === root.auth.account_gen)
                    root.queue = result.queue
                if (result.truncated_limit) root.tell(root.t("limited").arg(root.number(result.truncated_limit)))
            }
            if (callback) callback(result, error)
        })
    }

    function applyResult(method, data) {
        if (data.system) system = data.system
        if (data.auth) acceptAuth(data.auth)
        if (data.playback) playback = data.playback
        if (data.devices) devices = data.devices
        if (data.receiver) receiver = data.receiver
        if (data.queue) queue = data.queue
        if (data.sleep) sleep = data.sleep
        if (method.startsWith("library.")) mergeSaved(data.saved)
        if (method.startsWith("playback.") && !data.playback) {
            let patch = ({})
            for (let key of ["volume_percent", "muted", "shuffle", "repeat"])
                if (data[key] !== undefined) patch[key] = data[key]
            playback = Object.assign({}, playback, patch)
        }
    }

    function mergeSaved(values) {
        saved = Object.assign({}, Object.keys(saved).length > 2048 ? {} : saved, values)
    }
    // A page may omit saved state. Resolve the unknown visible batch in
    // one round trip and let later library events take precedence.
    function checkSaved(rows) {
        if (!signedIn || !client.surfacesVisible) return
        let uris = []
        for (let row of rows) {
            let item = row.item
            if (!item || !item.uri || item.saved != null || saved[item.uri] !== undefined || uris.includes(item.uri)) continue
            uris.push(item.uri)
            if (uris.length === 50) break
        }
        if (!uris.length) return
        let accountGen = auth.account_gen
        client.request("library.check", {uris:uris}, function(data) {
            if (accountGen !== root.auth.account_gen || !data || !data.saved) return
            let fresh = ({})
            for (let uri of uris)
                if (root.saved[uri] === undefined && typeof data.saved[uri] === "boolean") fresh[uri] = data.saved[uri]
            root.mergeSaved(fresh)
        })
    }

    function isSaved(item) { return saved[item.uri] === undefined ? !!item.saved : saved[item.uri] }
    function save(item) { rpc("library.set_saved", {uris: [item.uri], saved: !isSaved(item)}) }

    function authenticate(action) {
        loginBusy = true
        tell("")
        rpc("auth." + action, {}, function(_, error) {
            if (error) root.loginBusy = false
        })
    }

    function config() {
        return {device_name: settings.deviceName || "Omarchy Spotify",
            idle_shutdown_minutes: settings.idleShutdownMinutes === undefined ? 15 : Number(settings.idleShutdownMinutes),
            bitrate_kbps: parseInt(settings.audioQuality || "320", 10),
            observation_mode: F.mode(settings.observationMode || "Automatic")}
    }

    function syncConfig() {
        if (!ready) return
        let cfg = config()
        for (let key in cfg) {
            if (system[key] !== cfg[key]) {
                rpc("system.update_config", cfg)
                return
            }
        }
    }

    function configure(values) {
        if (!manifest || !manifest.barWidget) return
        let next = Object.assign({}, manifest.barWidget.defaults)
        for (let key in values)
            if (Object.prototype.hasOwnProperty.call(next, key)) next[key] = values[key]
        settings = next
        syncConfig()
    }

    function persist(key, value) {
        let next = Object.assign({}, settings)
        next[key] = value
        configure(next)
        if (shell) shell.updateEntryInline(pluginId, next)
    }

    function readSettings() {
        let cfg = shell && (shell.shellConfig || {bar: shell.barConfig})
        let layout = cfg && cfg.bar && cfg.bar.layout || {}
        let entries = cfg && cfg.plugins || []
        for (let section in layout) entries = entries.concat(layout[section])
        for (let row of entries) {
            if (row && row.id === pluginId) {
                configure(row)
                return
            }
        }
        configure(settings)
    }
    onManifestChanged: {
        if (manifest) readSettings()
        checkBackendVersion()
    }
    onShellChanged: if (shell) readSettings()
    Component.onCompleted: readSettings()
    Connections {
        target: root.shell
        ignoreUnknownSignals: true
        function onShellConfigChanged() { root.readSettings() }
        function onBarConfigChanged() { root.readSettings() }
    }

    function supports(key) {
        return signedIn && (!playback.capabilities || playback.capabilities[key] !== "unavailable")
    }

    function volume(delta) {
        if (ready && !supports("volume")) return "unavailable"
        rpc("playback.adjust_volume", {delta: delta})
        return "ok"
    }

    function seek(ms) {
        if (supports("seek") && playback.duration_ms)
            rpc("playback.seek", {position_ms: Math.max(0, Math.min(playback.duration_ms, Math.round(ms)))})
    }

    function transportAction(id) {
        switch (id) {
        case "play":
            if (!playback.item && playback.resume_preview) rpc("playback.resume_last")
            else if (supports(playing ? "pause" : "play") || !ready) rpc("playback.toggle")
            break
        case "next": case "previous": if (supports(id) || !ready) rpc("playback." + id); break
        case "shuffle": if (supports(id)) rpc("playback.set_shuffle", {enabled: !playback.shuffle}); break
        case "repeat":
            if (supports(id)) rpc("playback.set_repeat", {mode: playback.repeat === "context" ? "track"
                    : playback.repeat === "track" ? "off" : "context"})
            break
        case "mute": if (supports("volume")) rpc("playback.toggle_mute"); break
        case "up": case "down": volume(id === "up" ? 5 : -5); break
        case "forward": case "rewind":
            seek(F.position(playback, Date.now(), client.surfacesVisible) + (id === "forward" ? 10000 : -10000))
            break
        case "lyrics": if (showLyrics) lyrics.open(playback, artwork); break
        case "hints": persist("shortcutHints", settings.shortcutHints === "Off" ? "On" : "Off"); break
        }
    }

    LyricsBridge {
        id: lyrics
        onUnavailable: root.tell(root.t("lyricsMissing"), "not_found")
    }

    function transfer(device) {
        tell("")
        rpc("devices.transfer", {device_id: device.id})
    }

    function discoverLan(silent) {
        if (discoveringLan || !signedIn || !system.capabilities || !system.capabilities.lan_discovery) return
        discoveringLan = true
        if (silent) {
            let sentAt = client.revision
            let id = client.request("devices.discover_lan", {}, function(result, error) {
                root.discoveringLan = false
                if (!error && result && sentAt === root.client.revision)
                    root.applyResult("devices.discover_lan", result)
            })
            if (!id) discoveringLan = false
            return
        }
        let id = rpc("devices.discover_lan", {}, function(data) {
            root.discoveringLan = false
            if (data && data.partial) root.tell(root.t("partial"))
        })
        if (!id) discoveringLan = false
    }

    function diagnostics() {
        rpc("system.diagnostics", {}, function(data) {
            if (data) root.report = data.report
        })
    }

    function changePlaylist(method, params, done) {
        if (editingPlaylist) return
        editingPlaylist = true
        rpc("playlists." + method, params, function(data) {
            root.editingPlaylist = false
            if (!data) return
            if (method === "make_editable_copy")
                root.tell(root.t(data.original_removed ? "copiedRemoved" : "copiedKept")
                    .arg(root.number(data.copied_count)).arg(root.number(data.omitted_count)))
            else root.tell(root.t("playlistUpdated"))
            if (done) done(data)
        })
    }

    function registerWidget(widget) {
        if (widgets.indexOf(widget) < 0) widgets = widgets.concat([widget])
    }
    function unregisterWidget(widget) {
        widgets = widgets.filter(function(w) { return w && w !== widget })
    }
    function route(player) {
        let focused = Hyprland.focusedMonitor
        let target = widgets[0]
        for (let w of widgets) {
            let window = w ? w.QsWindow.window : null
            if (focused && window && window.screen && focused.name === window.screen.name) {
                target = w
                break
            }
        }
        return target ? target.togglePlayer(player) : "unavailable"
    }

    IpcHandler {
        target: "quickshell.spotify.player"
        function configuredPlayer(): string { return root.settings.shortcutPlayer || "Omarchy Music app" }
        function togglePlayer(): string { return root.route(configuredPlayer()) }
        function toggleMiniPlayer(): string { return root.route("Mini player") }
        function toggleFullPlayer(): string { return root.route("Full player") }
        function volumeUp(): string { return root.volume(5) }
        function volumeDown(): string { return root.volume(-5) }
    }
}
