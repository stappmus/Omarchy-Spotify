import QtQuick
import QtQuick.Layouts
import qs.Commons as C
import "theme"
import "../core/Format.js" as F

Rectangle {
    id: row
    required property var svc
    required property var browser
    required property var entry
    property bool current: false
    property bool hero: false
    readonly property var media: entry.item || ({})
    readonly property bool track: ["track", "episode"].includes(media.kind)
    readonly property bool playable: media.playable !== false && entry.available !== false
    readonly property bool saved: svc.isSaved(media)
    readonly property bool playing: !!media.uri && svc.now.uri === media.uri
        && (!browser.context || !svc.playback.occurrence_id || entry.occurrence_id === svc.playback.occurrence_id)
    signal pick()
    signal queueDragFinished(point point, var snapshot)
    color: hero ? C.Style.normalFill : hover.hovered ? C.Style.hoverFill : current ? C.Style.selectedFill : "transparent"
    border.width: hero || current ? 1 : 0
    border.color: current ? C.Color.accent : C.Style.normalBorderColor
    implicitHeight: C.Style.space(hero ? 88 : svc.artwork ? 60 : 46)
    clip: true
    HoverHandler { id: hover }
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: Qt.PointingHandCursor
        onClicked: event => {
            row.pick()
            if (event.button === Qt.RightButton) row.browser.menu(row.entry)
            else if (row.hero) row.browser.play(row.entry)
            else row.browser.activate(row.entry)
        }
    }
    RowLayout {
        anchors.fill: parent
        anchors.margins: C.Style.space(6)
        spacing: C.Style.space(5)
        Label {
            id: grip
            visible: row.browser.queueIndex(row.entry) >= 0
            text: "󰇠"
            muted: true
            HoverHandler { id: gripHover; cursorShape: queueDrag.active ? Qt.ClosedHandCursor : Qt.OpenHandCursor }
            DragHandler {
                id: queueDrag
                target: null
                acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
                grabPermissions: PointerHandler.CanTakeOverFromItems
                property var snapshot: null
                onActiveChanged: {
                    if (active) {
                        snapshot = row.browser.queueState
                        row.pick()
                    }
                }
                onGrabChanged: (transition, eventPoint) => {
                    if (transition === PointerDevice.UngrabExclusive && snapshot) {
                        row.queueDragFinished(row.mapFromItem(grip, eventPoint.position.x, eventPoint.position.y), snapshot)
                        snapshot = null
                    } else if (transition === PointerDevice.CancelGrabExclusive) snapshot = null
                }
            }
            Tip { visible: gripHover.hovered && !queueDrag.active; message: row.svc.t("reorderQueue") }
        }
        ArtworkTile {
            Layout.preferredWidth: parent.height
            Layout.preferredHeight: parent.height
            showArtwork: row.svc.artwork
            url: row.media.artwork_url || ""
        }
        ColumnLayout {
            Layout.leftMargin: 4
            Layout.fillWidth: true
            spacing: 2
            Label {
                Layout.fillWidth: true
                id: rowTitle
                text: row.media.name || row.svc.t("unavailable")
                color: row.playing ? C.Color.accent : row.playable ? Theme.popups.text : C.Color.muted
                font.bold: row.hero || row.playing
                font.pixelSize: row.hero ? Theme.font.heading : Theme.font.body
                HoverHandler { id: nameHover }
                Tip { visible: nameHover.hovered && rowTitle.truncated; message: rowTitle.text }
            }
            RowLayout {
                Layout.fillWidth: true
                spacing: 0
                Repeater {
                    model: (row.media.artists || []).map(a => ({person:a, browser:row.browser, count:row.media.artists.length}))
                    Label {
                        id: artist
                        required property var modelData
                        required property int index
                        Layout.maximumWidth: Math.max(1, parent.width / modelData.count)
                        text: (index ? ", " : "") + modelData.person.name
                        muted: true
                        font.underline: artistHover.hovered
                        HoverHandler { id: artistHover; cursorShape: Qt.PointingHandCursor }
                        TapHandler { gesturePolicy: TapHandler.WithinBounds; onTapped: artist.modelData.browser.go("artist", artist.modelData.person) }
                    }
                }
                Label {
                    Layout.fillWidth: true
                    muted: true
                    text: row.media.album && row.media.album.name ? " · " + row.media.album.name
                        : row.media.artists && row.media.artists.length ? ""
                        : row.media.subtitle || row.media.owner_name || row.svc.t(row.media.kind || "unavailable")
                    font.underline: !!row.media.album && albumHover.hovered
                    HoverHandler { id: albumHover; enabled: !!row.media.album; cursorShape: Qt.PointingHandCursor }
                    TapHandler { gesturePolicy: TapHandler.WithinBounds; enabled: !!row.media.album; onTapped: row.browser.go("album", row.media.album) }
                }
            }
        }
        Label { muted: true; visible: !!row.media.duration_ms && row.width > 510; text: F.clock(row.media.duration_ms) }
        ControlButton {
            focusPolicy: Qt.NoFocus
            visible: !!row.media.uri
            icon: row.saved ? "󰋑" : "󰋕"
            selected: row.saved
            description: row.svc.t(row.saved ? "unsave" : "save")
            onClicked: row.svc.save(row.media)
        }
        ControlButton {
            focusPolicy: Qt.NoFocus
            icon: "󰐕"
            visible: row.track && row.width > 530
            description: row.svc.t("addPlaylist")
            onClicked: row.browser.menu({add: true, item: row.media})
        }
        ControlButton {
            focusPolicy: Qt.NoFocus
            icon: "󰐊"
            label: row.hero ? row.svc.t("start") : ""
            selected: row.hero
            enabled: row.playable
            description: row.svc.t("start")
            onClicked: row.browser.play(row.entry)
        }
        ControlButton {
            focusPolicy: Qt.NoFocus
            icon: "󰇙"
            description: row.svc.t("more")
            onClicked: { row.pick(); row.browser.menu(row.entry) }
        }
    }
}
