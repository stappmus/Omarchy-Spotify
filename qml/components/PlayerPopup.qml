import QtQuick
import QtQuick.Layouts
import QtQuick.Controls as QQ
import qs.Commons as C
import "theme"
import qs.Ui as Ui

QQ.Popup {
    id: popup
    required property var browser
    required property var registry
    readonly property var svc: browser.svc
    property string mode: ""
    property string snapshotId: ""
    property var entry: ({})
    readonly property var media: entry.item || ({})
    readonly property bool naming: mode === "create" || mode === "makeCopy"
    readonly property var rows: choices()
    modal: true
    focus: true
    padding: 14
    x: (parent.width - width) / 2
    y: (parent.height - height) / 2
    width: Math.min(parent.width - 24, C.Style.space(mode === "help" ? 530 : 420))
    height: Math.min(parent.height - 24, C.Style.space(mode === "help" ? 570 : naming ? 200 : Math.min(490, 94 + rows.length * 40)))
    background: Rectangle {
        color: C.Util.alpha(Theme.popups.background, 1)
        border.color: Theme.popups.border
    }
    function show(name, data) {
        snapshotId = browser.page.snapshot_id || ""
        entry = data || {}
        mode = name
        registry.held = 0
        if (mode === "devices") {
            svc.devicePicker = true
            svc.rpc("devices.list", {refresh:true})
            svc.discoverLan(true)
        }
        field.text = mode === "makeCopy" ? media.name : ""
        open()
        Qt.callLater(function() {
            if (popup.naming) { field.forceActiveFocus(); field.selectAll() }
            else if (popup.mode === "help") help.forceActiveFocus()
            else { actions.currentIndex = 0; actions.forceActiveFocus() }
        })
    }
    Connections {
        target: popup.svc
        function onAccountReset() { popup.close() }
    }
    onClosed: { svc.devicePicker = false; mode = ""; entry = ({}) }
    function choices() {
        let opts = []
        function add(key, fn, label, selected, disabled) {
            opts.push({label: label || popup.svc.t(key), run: fn, selected: !!selected, disabled: !!disabled})
        }
        if (mode === "devices") {
            svc.devices.forEach(function(device) {
                let blocked = device.reachability === "unavailable" || (device.capabilities
                    && device.capabilities.transfer === "unavailable" && !device.activation_required)
                let suffix = device.is_active ? "active" : device.is_selected ? "selected" : device.reachability
                add("", function() { popup.svc.transfer(device); popup.close() },
                    device.name + "  ·  " + popup.svc.t(suffix), device.is_active, blocked)
                if (!device.is_active && !device.is_selected && !blocked)
                    add("", function() { popup.svc.rpc("devices.select", {device_id:device.id}); popup.close() },
                        popup.svc.t("select").arg(device.name))
            })
            add("refresh", function() {
                popup.svc.rpc("devices.list", {refresh:true})
                popup.svc.discoverLan(true)
            })
            if (svc.system.capabilities && svc.system.capabilities.lan_discovery)
                add("discoverLan", function() { popup.svc.discoverLan(false) }, "", false, svc.discoveringLan)
        } else if (mode === "sleep") {
            for (let mins of [15, 30, 45, 60, 90]) {
                add("", function() { popup.svc.rpc("sleep.set", {mode:"minutes", minutes:mins}); popup.close() },
                    svc.t("minutes").arg(svc.number(mins)))
            }
            for (let timer of ["track","context"])
                add("end." + timer, function() { popup.svc.rpc("sleep.set", {mode:timer}); popup.close() },
                    "", svc.sleep.mode === timer)
            add("off", function() { popup.svc.rpc("sleep.clear"); popup.close() }, "", svc.sleep.mode === "off")
        } else if (mode === "addPlaylist") {
            add("create", function() { popup.show("create", {add:true, item:popup.media}) })
            svc.playlists.forEach(function(pl) {
                if (pl.editable) add("", function() { popup.addTo(pl.id) }, pl.name)
            })
        } else if (mode === "more") {
            let track = media.kind === "track" || media.kind === "episode"
            if (entry.available !== false && media.playable !== false)
                add("start", function() { popup.browser.play(popup.entry); popup.close() })
            if (track) {
                add("enqueue", function() {
                    popup.svc.rpc("queue.add", {uri:popup.media.uri}, function(result) {
                        if (result) popup.svc.tell(popup.svc.t("queued"))
                    })
                    popup.close()
                })
                add("addPlaylist", function() { popup.show("addPlaylist", popup.entry) })
            }
            add(svc.isSaved(media) ? "unsave" : "save", function() { popup.svc.save(popup.media); popup.close() })
            if (media.album) add("album", function() { popup.browser.go("album", popup.media.album); popup.close() })
            for (let a of media.artists || [])
                add("", function() { popup.browser.go("artist", a); popup.close() }, a.name)
            if (media.kind === "track" || media.kind === "artist")
                add("radio", function() {
                    popup.svc.rpc("playback.start_radio", {seed_uri:popup.media.uri, seed_name:popup.media.name,
                        seed_artist:popup.media.subtitle || ""})
                    popup.close()
                })
            if (media.kind === "playlist" && !media.editable)
                add("makeCopy", function() { popup.show("makeCopy", popup.entry) })
            if (browser.queueIndex(entry) > 0) {
                const snapshot = browser.queueState
                add("moveToFront", function() { popup.browser.moveQueue(popup.entry, 0, snapshot); popup.close() })
            }
            if (entry.occurrence_id && browser.tab === "playlist" && !browser.searching && browser.page.editable && browser.page.snapshot_id) {
                if (browser.canReorder && entry.source_index > 0)
                    add("moveUp", function() { popup.browser.edit(popup.entry, -1, popup.snapshotId); popup.close() })
                if (browser.canReorder && entry.source_index + 1 < browser.page.total)
                    add("moveDown", function() { popup.browser.edit(popup.entry, 1, popup.snapshotId); popup.close() })
                add("remove", function() { popup.browser.edit(popup.entry, 0, popup.snapshotId); popup.close() })
            }
        }
        return opts
    }
    function addTo(id) {
        svc.changePlaylist("add_items", {playlist_id:id, uris:[media.uri]})
        close()
    }
    function submit() {
        if (!field.text.trim() || svc.editingPlaylist) return
        let params = {name:field.text.trim()}
        let adding = entry.add
        let uri = media.uri
        if (mode === "makeCopy") params.playlist_id = media.id
        svc.changePlaylist(mode === "create" ? "create" : "make_editable_copy", params, function(data) {
            if (adding) popup.svc.changePlaylist("add_items", {playlist_id:data.playlist.id, uris:[uri]})
            else popup.browser.go("playlist", data.playlist)
        })
        close()
    }
    contentItem: ColumnLayout {
        spacing: 6
        RowLayout {
            Label {
                Layout.fillWidth: true
                text: popup.mode === "more" ? popup.media.name || "" : popup.svc.t(popup.mode)
                font.pixelSize: Theme.font.title
                font.bold: true
            }
            ControlButton { icon: "󰅖"; description: popup.svc.t("close"); onClicked: popup.close() }
        }
        Label {
            Layout.fillWidth: true
            muted: true
            maximumLineCount: 2
            wrapMode: Text.Wrap
            visible: !!text
            text: popup.mode === "makeCopy" ? popup.svc.t("copyInfo") : popup.mode === "help" ? popup.svc.t("keyInfo")
                : popup.mode === "devices" ? popup.svc.t("transferInfo")
                : popup.mode === "sleep" && popup.svc.sleep.mode === "minutes" ? popup.svc.t("remaining").arg(popup.svc.number(Math.ceil(popup.svc.sleep.remaining_secs / 60))) : ""
        }
        Ui.TextField {
            id: field
            Layout.fillWidth: true
            visible: popup.naming
            maximumLength: 100
            placeholderText: popup.svc.t("playlistName")
            onAccepted: popup.submit()
        }
        ControlButton {
            Layout.alignment: Qt.AlignRight
            selected: true
            visible: popup.naming
            enabled: !!field.text.trim() && !popup.svc.editingPlaylist
            label: popup.svc.t(popup.mode)
            onClicked: popup.submit()
        }
        HelpList {
            id: help
            svc: popup.svc
            registry: popup.registry
            Layout.fillHeight: true
            Layout.fillWidth: true
            visible: popup.mode === "help"
            Keys.onPressed: event => {
                if (popup.registry.match(event.key, event.modifiers) === "help") {
                    popup.close()
                    event.accepted = true
                }
            }
        }
        ListView {
            id: actions
            Layout.fillWidth: true
            Layout.fillHeight: true
            visible: !popup.naming && !help.visible
            clip: true
            model: popup.rows
            QQ.ScrollBar.vertical: QQ.ScrollBar {}
            FastScrollHandler { parent: actions; flickable: actions }
            Keys.onReturnPressed: if (currentItem && currentItem.enabled) currentItem.clicked()
            Keys.onEnterPressed: if (currentItem && currentItem.enabled) currentItem.clicked()
            delegate: ControlButton {
                required property var modelData
                width: actions.width - 10
                height: C.Style.space(38)
                label: modelData.label
                enabled: !modelData.disabled
                alignStart: true
                focusPolicy: Qt.NoFocus
                selected: modelData.selected || (actions.activeFocus && ListView.isCurrentItem)
                onClicked: modelData.run()
            }
        }
    }
}
