import QtQuick
import QtQuick.Layouts
import qs.Commons as C
import "theme"
import "../core/Format.js" as F

FocusScope {
    id: root
    required property var svc
    required property var registry
    required property bool showing
    property bool mini: false
    readonly property var p: svc.playback
    readonly property var item: svc.now
    readonly property bool saved: svc.isSaved(item)
    readonly property bool narrow: width < 820
    readonly property bool ticking: showing && visible && svc.playing && p.duration_ms > 0
    property double nowMs: Date.now()
    signal action(string name)
    onTickingChanged: nowMs = Date.now()
    Timer { running: root.ticking; interval: 50; repeat: true; onTriggered: root.nowMs = Date.now() }
    implicitHeight: mini ? C.Style.space(262) : C.Style.space(92)
    clip: true

    component Key: ControlButton {
        required property var player
        registry: player.registry
        description: player.svc.t(action)
        onClicked: player.action(action)
        inset: 4
    }
    component Link: Label {
        id: link
        required property var player
        property string action
        Layout.fillWidth: true
        font.underline: hover.hovered && enabled
        focusPolicy: Qt.TabFocus
        color: activeFocus || font.underline ? C.Color.accent : muted ? C.Color.muted : Theme.popups.text
        Keys.onReturnPressed: player.action(action)
        HoverHandler { id: hover; cursorShape: Qt.PointingHandCursor }
        TapHandler { onTapped: link.player.action(link.action) }
        Tip { visible: hover.hovered; message: link.text + "  ·  " + link.player.registry.keys(link.action) }
    }
    RowLayout {
        id: media
        anchors.left: parent.left
        anchors.top: parent.top
        width: root.mini ? parent.width : Math.min(parent.width * 0.28, 300)
        height: root.mini ? parent.height * 0.29 : parent.height
        spacing: C.Style.space(9)
        ArtworkTile {
            Layout.preferredWidth: root.mini ? media.height : Math.min(media.height - 8, root.narrow ? 46 : 68)
            Layout.preferredHeight: width
            showArtwork: root.svc.artwork
            vinyl: root.mini && root.svc.settings.showVinylRecord === "On"
            spinning: root.ticking
            url: root.item.artwork_url || ""
        }
        ColumnLayout {
            Layout.fillWidth: true
            spacing: C.Style.space(3)
            Label {
                id: titleLabel
                Layout.fillWidth: true
                font.bold: true
                font.pixelSize: root.mini ? Theme.font.title : Theme.font.subtitle
                text: root.item.name || root.item.title || root.svc.t("idle")
                HoverHandler { id: titleHover }
                Tip { visible: titleHover.hovered && titleLabel.truncated; message: titleLabel.text }
            }
            Link {
                player: root
                action: "artist"
                text: F.artist(root.item)
                enabled: !!(root.item.artists && root.item.artists.length)
            }
            Link {
                player: root
                action: "album"
                muted: true
                text: root.item.album ? root.item.album.name || String(root.item.album) : ""
                enabled: !!(root.item.album && root.item.album.id)
            }
        }
        ControlButton {
            visible: (root.item.kind === "track" || root.item.kind === "episode") && !!root.item.uri
            icon: root.saved ? "󰋑" : "󰋕"
            selected: root.saved
            description: root.svc.t(root.saved ? "unsave" : "save")
            onClicked: root.svc.save(root.item)
        }
    }
    RowLayout {
        id: transport
        anchors.horizontalCenter: parent.horizontalCenter
        y: root.mini ? parent.height * 0.51 : parent.height * 0.09
        spacing: root.narrow && !root.mini ? 0 : C.Style.space(7)
        Key { player: root; icon: "󰒟"; action: "shuffle"; selected: !!root.p.shuffle; enabled: root.svc.supports(action) }
        Key { player: root; icon: "󰒮"; action: "previous"; enabled: root.svc.supports(action) }
        Key {
            player: root
            icon: root.svc.playing ? "󰏤" : "󰐊"
            glyphSize: Theme.font.display
            action: "play"
            enabled: root.svc.supports(root.svc.playing ? "pause" : "play") || !!root.p.resume_preview
        }
        Key { player: root; icon: "󰒭"; action: "next"; enabled: root.svc.supports(action) }
        Key {
            player: root
            icon: root.p.repeat === "track" ? "󰑘" : "󰑖"
            action: "repeat"
            selected: !!root.p.repeat && root.p.repeat !== "off"
            enabled: root.svc.supports(action)
        }
        Key { player: root; icon: "󰝚"; action: "lyrics"; visible: root.svc.showLyrics; enabled: root.item.kind === "track" }
    }
    Item {
        id: timeline
        anchors.horizontalCenter: parent.horizontalCenter
        width: root.mini ? parent.width : parent.width - 2 * (media.width + 10)
        height: root.mini ? parent.height * 0.2 : parent.height * 0.4
        y: root.mini ? media.height + 4 : parent.height * 0.54
        Label {
            id: elapsed
            muted: true
            text: F.clock(seek.liveValue)
            anchors.left: parent.left
            anchors.bottom: parent.bottom
            anchors.bottomMargin: root.mini ? 0 : (parent.height - height) / 2
        }
        PlaybackSlider {
            id: seek
            svc: root.svc
            observed: F.position(root.p, root.nowMs, root.ticking)
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.leftMargin: root.mini ? 0 : elapsed.width + 4
            anchors.rightMargin: root.mini ? 0 : total.width + 4
            anchors.verticalCenter: parent.verticalCenter
            anchors.verticalCenterOffset: root.mini ? -elapsed.height / 2 : 0
        }
        Label {
            id: total
            muted: true
            text: F.clock(root.p.duration_ms)
            anchors.right: parent.right
            anchors.baseline: elapsed.baseline
        }
    }
    ColumnLayout {
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        anchors.verticalCenterOffset: root.mini ? parent.height * 0.235 : 0
        width: root.mini ? parent.width : media.width
        spacing: 2
        RowLayout {
            Layout.fillWidth: true
            spacing: 1
            Key {
                player: root
                icon: "󰋋"
                label: root.narrow ? "" : root.svc.deviceLabel
                description: root.svc.deviceLabel
                Layout.fillWidth: true
                Layout.minimumWidth: 28
                action: "devices"
                visible: !root.mini
            }
            Key { player: root; icon: "󰔛"; action: "sleep"; visible: !root.mini; selected: !!root.svc.sleep.mode && root.svc.sleep.mode !== "off" }
            Key { player: root; icon: root.p.muted || root.p.volume_percent === 0 ? "󰝟" : "󰕾"; action: "mute"; enabled: root.svc.supports("volume") }
            PlaybackSlider {
                Layout.fillWidth: true
                id: volumeSlider
                Layout.preferredWidth: root.mini ? 260 : 95
                Layout.minimumWidth: 48
                svc: root.svc
                volume: true
                observed: root.p.muted ? 0 : root.p.volume_percent || 0
                Tip { visible: volumeSlider.dragging; message: root.svc.number(Math.round(volumeSlider.liveValue)) + "%" }
            }
        }
        Label {
            Layout.fillWidth: true
            horizontalAlignment: Text.AlignHCenter
            muted: true
            visible: !root.mini && (root.narrow || !!root.pendingName)
            text: root.svc.deviceLabel
        }
    }
    readonly property string pendingName: svc.pending.target_device_name || ""
    Rectangle {
        visible: root.mini
        width: parent.width
        height: 1
        color: C.Style.selectedFill
        y: parent.height * 0.83
    }
    RowLayout {
        visible: root.mini
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        Label { Layout.fillWidth: true; text: root.svc.deviceLabel; muted: true }
        Key { player: root; icon: "󰏌"; action: "open"; label: description }
    }
}
