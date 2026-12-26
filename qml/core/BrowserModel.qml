import QtQuick
import "Format.js" as F

QtObject {
    id: root
    required property var svc
    property bool active: false
    property string tab: "home"
    property var entity: ({})
    property var page: ({})
    property var history: []
    property string query: ""
    property bool global: false
    property string searchKind: "track"
    property string sort: "default"
    property int scanCount: 0
    property double serial: 0
    property double requestId: 0
    property bool loading: false
    property bool failed: false
    property int selected: 0
    property real scroll: 0
    readonly property bool searching: global && !!query.trim()
    readonly property bool detail: ["artist", "show", "album"].includes(tab)
    readonly property bool collection: ["liked", "albums", "artists", "shows", "playlist", "discover"].includes(tab)
    readonly property var header: searching ? {} : detail ? page.item || entity : tab === "playlist" ? entity : {}
    readonly property string title: searching ? svc.t("search") : header.name || svc.t(tab)
    readonly property string context: !searching && !query && sort === "default"
        ? page.context_uri || (tab === "album" || tab === "show" ? entity.uri : "") || "" : ""
    readonly property var rows: makeRows()
    readonly property bool canReorder: !searching && tab === "playlist" && page.editable === true
        && !!page.snapshot_id && !query && sort === "default"
    readonly property var queueState: svc.queue || ({})
    readonly property string queueOwner: svc.playback ? svc.playback.active_device_id || "" : ""
    readonly property bool canMoveQueue: active && tab === "queue" && !searching && !query
        && !!queueOwner && !!svc.playback.active_is_local && svc.receiver.lifecycle === "ready"
        && queueState.owner_id === queueOwner && (queueState.manual_order || []).length > 1
        && queueState.manual_order.every(uid => !!uid)
        && new Set(queueState.manual_order).size === queueState.manual_order.length
    property bool movingQueue: false
    signal loaded()
    signal menu(var entry)

    property Connections events: Connections {
        target: root.svc
        function onResynced() { root.refresh(false) }
        function onSignedInChanged() { if (root.svc.signedIn) Qt.callLater(root.ensure) }
        function onAccountReset() {
            root.cancel()
            root.history = []
            root.restore({tab: "home"})
        }
        function onCollectionChanged(id) {
            if (!root.searching && (root.tab === "playlists" || (root.tab === "playlist" && (!id || id === root.entity.id))))
                root.refresh(true)
        }
    }
    onQueueOwnerChanged: {
        if (active && tab === "queue" && !searching) queueRefresh.restart()
    }
    property Timer queueRefresh: Timer {
        interval: 200
        onTriggered: if (root.active && root.tab === "queue" && !root.searching) root.refresh(false)
    }
    property Timer debounce: Timer { interval: 260; onTriggered: root.refresh(false) }

    function ensure() {
        if (!loading && !Object.keys(page).length) refresh(false)
    }

    function state() {
        return {tab: tab, entity: entity, page: page, query: query, global: global, searchKind: searchKind,
            sort: sort, selected: selected, scroll: scroll}
    }

    function restore(s) {
        cancel()
        tab = s.tab
        entity = s.entity || {}
        global = !!s.global
        query = s.query || ""
        sort = s.sort || "default"
        searchKind = s.searchKind || "track"
        page = s.page || {}
        selected = s.selected || 0
        scroll = s.scroll || 0
        ensure()
        loaded()
    }

    function go(name, item) {
        if (tab === name && !item && !query && !global) return
        history = history.slice(-15).concat([state()])
        restore({tab: name, entity: item ? Object.assign({kind: name}, item) : {}})
    }
    function back() {
        if (!history.length) return false
        let s = history[history.length - 1]
        history = history.slice(0, -1)
        restore(s)
        return true
    }

    function cancel() {
        debounce.stop()
        serial++
        if (requestId && svc.ready) svc.rpc("system.cancel", {request_id: requestId})
        requestId = 0
        loading = failed = false
    }
    function search(value, everywhere) {
        let was = searching || collection
        cancel()
        query = value
        global = everywhere
        selected = scroll = 0
        if (was || searching || collection) {
            page = ({})
            loading = true
            debounce.restart()
        }
    }
    function refresh(force, append, continuing) {
        cancel()
        if (!active || !svc.signedIn || (tab === "settings" && !searching)) return
        if (!searching && tab === "playlists") { loaded(); return }
        if (!continuing) scanCount = 0
        let method, params
        let cursor = append ? page.next_cursor : ""
        if (searching) {
            method = "search.query"
            params = {query: query.trim(), types: [searchKind], cursor: cursor || "", limit: 40}
        } else if (tab === "home") {
            method = "home.get"
            params = {refresh: force}
        } else if (tab === "queue") {
            method = "queue.get"
            params = {}
        } else if (detail) {
            method = "detail.get"
            params = {kind: tab, id: entity.id, refresh: force}
        } else {
            method = "collections.get"
            let kinds = {liked: "liked_tracks", albums: "saved_albums", artists: "followed_artists", shows: "saved_shows"}
            params = {kind: kinds[tab] || tab, limit: 50, cursor: cursor || "", filter: query.trim(),
                sort: sort, refresh: force, scan_limit: 5 - scanCount}
            if (entity.id) params.id = entity.id
        }
        loading = true
        let token = serial
        requestId = svc.rpc(method, params, function(data, error) {
            if (root.serial !== token) return
            root.requestId = 0
            root.loading = false
            root.failed = !!error
            if (!data) return
            let next = root.searching ? data.results[root.searchKind] || {} : data
            if (append && next.items) {
                if (root.page.snapshot_id && next.snapshot_id !== root.page.snapshot_id) {
                    root.refresh(true)
                    return
                }
                next.items = (root.page.items || []).concat(next.items)
            }
            // Respect a server pause even if it arrives before our local
            // budget is exhausted. Some providers deliver one page per RPC.
            let scanning = root.collection && !root.searching && !!root.query.trim()
            if (scanning) {
                root.scanCount += Math.max(1, Number(next.scanned_pages) || 1)
                next.scanned_pages = root.scanCount
                if (next.next_cursor && (root.scanCount >= 5 || cursor === next.next_cursor))
                    next.scan_paused = true
            }
            root.page = next
            if (scanning && next.next_cursor && !next.scan_paused && !next.complete) {
                root.refresh(false, true, true)
                return
            }
            root.loaded()
        })
    }

    function makeRows() {
        let rows = []
        let needle = query.toLowerCase().trim()
        function section(label, items) {
            let entries = []
            for (let e of items || []) {
                if (!e) continue
                let m = e.item || e
                if (needle && !root.searching && (!root.collection || root.tab === "discover") && ![m.name, F.artist(m),
                        m.album && m.album.name].join(" ").toLowerCase().includes(needle)) continue
                entries.push(e.item ? e : {item: m, available: true})
            }
            if (!entries.length) return
            if (label) rows.push({heading: label})
            rows = rows.concat(entries)
        }
        if (searching || collection) section("", page.items)
        else if (tab === "playlists") section("", svc.playlists)
        else if (tab === "home") {
            section(svc.t("continue"), [page.continue_listening])
            section(svc.t("recent"), page.local_recent)
            section(svc.t("recentLists"), page.recent_playlists)
            section(svc.t("albums"), page.saved_albums)
            section(svc.t("discover"), page.discover_playlists)
            section(svc.t("artists"), page.followed_artists)
        } else if (tab === "queue") {
            section(svc.t("now"), [svc.queue.current])
            section(svc.t("upcoming"), svc.queue.upcoming)
        } else if (detail) {
            for (let part of page.sections || []) section(part.title, part.entries)
        }
        return rows
    }

    function queueIndex(entry) {
        if (!canMoveQueue || !entry || !String(entry.occurrence_id).startsWith("queue:manual:")) return -1
        return queueState.manual_order.indexOf(entry.occurrence_id.slice("queue:manual:".length))
    }

    function moveQueue(entry, to, snapshot) {
        let from = queueIndex(entry)
        if (movingQueue || from < 0 || from === to || to < 0 || to >= queueState.manual_order.length) return false
        if (snapshot !== queueState || snapshot.owner_id !== queueOwner) return false
        movingQueue = true
        svc.rpc("queue.move", {owner_id: snapshot.owner_id, expected: snapshot.manual_order, from: from, to: to},
            function(data, error) {
                root.movingQueue = false
                if (!root.active || root.tab !== "queue" || root.searching) return
                if (error || !data || !data.queue) root.refresh(false)
                let selected = root.rows.findIndex(row => row.occurrence_id === entry.occurrence_id)
                if (selected >= 0) {
                    root.selected = selected
                    root.loaded()
                }
            })
        return true
    }

    function play(entry) {
        if (!entry || !entry.item || entry.available === false || entry.item.playable === false) return
        let params = F.load(entry, rows, context)
        if (params.uris && params.uris.length === 100 && rows.length > 100) svc.tell(svc.t("limited").arg(svc.number(100)))
        svc.rpc("playback.load", params)
    }
    function activate(entry) {
        if (!entry || !entry.item) return
        let m = entry.item
        if (m.kind === "track" || m.kind === "episode") play(entry)
        else go(m.kind, m)
    }
    function edit(entry, delta, snapshot) {
        if (snapshot !== page.snapshot_id) {
            svc.fail({code: "conflict"})
            return
        }
        if (!page.editable || !page.snapshot_id || !entry.occurrence_id || (delta && !canReorder)) return
        let params = {playlist_id: entity.id, snapshot_id: page.snapshot_id}
        if (delta) Object.assign(params, F.move(entry, delta))
        else params.occurrences = [F.occurrence(entry)]
        svc.changePlaylist(delta ? "reorder" : "remove_items", params, function() {
            root.refresh(true)
        })
    }
}
