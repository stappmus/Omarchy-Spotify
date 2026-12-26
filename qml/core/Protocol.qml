import QtQuick

// Transport independent. A socket lifetime is a revision epoch. Never replay
// in-flight mutations after a disconnect or deliver them to a new account.
QtObject {
    id: root
    property bool connected: false
    property bool suspended: false
    property bool ready: false
    property bool seenSnapshot: false
    property int connections: 0
    property bool surfacesVisible: false
    property bool devicesVisible: false
    property bool fullPlayerClosed: false
    onSurfacesVisibleChanged: if (surfacesVisible) fullPlayerClosed = false
    property int retries: 0
    property double revision: -1
    property double generation: -1
    property double sequence: 0
    property var pending: ({})
    property double syncing: 0
    signal send(string line)
    signal snapshot(var data)
    signal eventReceived(string name, var data)
    signal retry()
    signal reopenRequested()
    signal exhausted()
    signal fault(string code)

    function opened() {
        backoff.stop()
        connections++
        connected = true
        suspended = false
        revision = -1
        sync(true)
    }

    function sync(hello) {
        if (syncing || !connected || suspended) return
        ready = false
        syncing = request(hello ? "system.hello" : "system.get_snapshot", hello
            ? {client_name: "omarchy-shell", client_version: "2.1.6", surfaces_visible: surfacesVisible} : {},
            function(result, error) {
                root.syncing = 0
                if (error || !result || !result.snapshot || !result.snapshot.auth || !(result.revision >= 0)) {
                    root.fault(error ? error.code : "invalid_request")
                    return
                }
                if ((hello && root.connections > 1) || result.revision < root.revision) {
                    root.sync(false)
                    return
                }
                root.revision = result.revision
                root.generation = result.snapshot.auth.account_gen
                root.seenSnapshot = true
                root.retries = 0
                root.ready = true
                root.snapshot(result.snapshot)
                root.demand()
            })
    }

    function demand(closedFullPlayer) {
        if (closedFullPlayer && !surfacesVisible) fullPlayerClosed = true
        if (!ready) return
        let params = {surfaces_visible: surfacesVisible, devices_visible: devicesVisible}
        if (fullPlayerClosed) params.full_player_closed = true
        if (request("system.set_demand", params)) fullPlayerClosed = false
    }

    function request(method, params, callback) {
        if (!connected || suspended || (!ready && method !== "system.hello" && method !== "system.get_snapshot")) return 0
        // An aborted request may never receive a response. Retire it now so
        // its watchdog cannot fire after navigation or a cancelled scan.
        if (method === "system.cancel" && params) delete pending[params.request_id]
        let packet = {v: 2, id: ++sequence, method: method, params: params || {}}
        if (generation >= 0 && !method.startsWith("system.")) packet.account_gen = generation
        let line = JSON.stringify(packet)
        if (!fits(line)) {
            if (callback) callback(null, {code: "invalid_request"})
            return 0
        }
        pending[sequence] = {method: method, gen: packet.account_gen, callback: callback,
            deadline: Date.now() + (method === "auth.begin_login" ? 300000 : 30000)}
        watchdog.start()
        send(line + "\n")
        return packet.id
    }

    function fits(line) {
        if (line.length > 1048576) return false
        if (line.length <= 349525) return true
        try { return encodeURIComponent(line).replace(/%../g, "_").length <= 1048576 } catch (_) { return false }
    }

    function receive(line) {
        if (!connected || suspended) return
        if (!fits(line)) { fault("invalid_request"); return }
        let msg
        try { msg = JSON.parse(line) } catch (_) { fault("invalid_request"); return }
        if (!msg || msg.v !== 2) { fault("unsupported_version"); return }
        if (msg.type === "response") {
            let task = pending[msg.id]
            if (!task || typeof msg.id !== "number") return
            delete pending[msg.id]
            let stale = task.gen !== undefined && task.gen !== generation
            if (task.callback) {
                if (stale) task.callback(null, {code: "stale_account"})
                else if (msg.ok === true) task.callback(msg.result || {}, null)
                else task.callback(null, msg.error || {code: "internal_error"})
            }
            return
        }
        if (msg.type !== "event" || !msg.data || typeof msg.revision !== "number") return
        if (msg.event === "system.suspending") {
            suspended = true
            backoff.stop()
            eventReceived(msg.event, msg.data)
            closed()
            if (msg.data.reason === "player_closed" && surfacesVisible) reopenRequested()
            return
        }
        if (msg.revision <= revision) return
        let gap = revision < 0 || msg.revision !== revision + 1
        revision = msg.revision
        if (gap || !ready) { sync(false); return }
        if (msg.event === "auth.changed") generation = msg.data.account_gen
        eventReceived(msg.event, msg.data)
    }

    function closed() {
        connected = ready = false
        syncing = 0
        watchdog.stop()
        let lost = pending
        pending = ({})
        if (!suspended && !backoff.running) {
            if (retries < 5) {
                backoff.interval = 400 * Math.pow(2, retries++)
                backoff.start()
            } else exhausted()
        }
        for (let key in lost) {
            let task = lost[key]
            if (task.callback && !task.method.startsWith("system.hello") && task.method !== "system.get_snapshot")
                task.callback(null, {code: "cancelled", uncertain: true})
        }
    }

    property Timer backoff: Timer { onTriggered: if (!root.suspended) root.retry() }
    property Timer watchdog: Timer {
        interval: 1000
        repeat: true
        onTriggered: {
            for (let key in root.pending) {
                let task = root.pending[key]
                if (task.deadline > Date.now()) continue
                delete root.pending[key]
                if (task.callback) task.callback(null, {code: "timeout", uncertain: true})
            }
            if (!Object.keys(root.pending).length) stop()
        }
    }
}
