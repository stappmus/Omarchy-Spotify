import QtQuick
import qs.Commons as C
import "qml/components/theme"
import qs.Ui as Ui
import "qml/components"
import "qml/core/Format.js" as F
import "SpotifyBridge.js" as Bridge

Ui.BarWidget {
    id: root
    moduleName: "quickshell.spotify"
    readonly property var barApi: bar
    readonly property var host: barApi ? barApi.shell : null
    function ownService() {
        var live = host && typeof host.serviceFor === "function" ? host.serviceFor(moduleName) : null
        return live ? live : Bridge.current()
    }
    property var svc: ownService()
    Timer {
        interval: 1000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: {
            var next = root.ownService()
            if (next !== root.svc) root.svc = next
        }
    }
    readonly property var media: svc ? svc.now : ({})
    readonly property string title: media.name || media.title || ""
    readonly property string artist: F.artist(media)
    readonly property string caption: !svc || vertical || !title || (!svc.playing && settings.showPausedTrack === "Off")
        ? "" : [settings.showTrackTitle !== "Off" ? title : "", settings.showArtistName === "On" ? artist : ""].filter(Boolean).join(" — ")
    readonly property string surfaceKey: "mini-" + String(root)
    property bool opened: false
    property bool context: false
    property bool popoutSwitchClosing: false
    implicitWidth: button.implicitWidth
    implicitHeight: button.implicitHeight

    function sync() {
        if (svc) {
            svc.configure(settings)
            svc.registerWidget(root)
        }
    }
    Component.onCompleted: sync()
    onSettingsChanged: sync()
    onSvcChanged: sync()
    Component.onDestruction: if (svc) {
        svc.unregisterWidget(root)
        svc.surface(surfaceKey, false)
    }
    onOpenedChanged: if (svc) svc.surface(surfaceKey, opened)
    function open() { opened = true }
    onContextChanged: if (mini.player) mini.player.menu = context
    function close() { opened = false; context = false }
    function closeForPopoutSwitch() { close() }
    function full(payload) {
        if (!host) return
        close()
        if (host.isPluginOpen(moduleName)) host.hide(moduleName)
        Qt.callLater(function() {
            if (root.host) root.host.summon(root.moduleName, JSON.stringify(payload))
        })
    }
    function togglePlayer(player) {
        if (!host) return "unavailable"
        if (player === "Full player") {
            if (host.isPluginOpen(moduleName)) { host.hide(moduleName); return "closed" }
            full({})
        } else if (player === "Mini player") {
            if (opened) { close(); return "closed" }
            if (host.isPluginOpen(moduleName)) host.hide(moduleName)
            Qt.callLater(function() { if (root.bar) root.open() })
        } else {
            barApi.run("omarchy launch spotify")
            return "launched"
        }
        return "opened"
    }

    Ui.WidgetButton {
        id: button
        anchors.fill: parent
        bar: root.bar
        text: ""
        labelVisible: !root.caption
        tooltipText: F.neutral(root.title ? [root.title, root.artist].filter(Boolean).join(" — ") : "Omarchy Spotify")
        readonly property int cap: Math.max(0, Number(root.setting("maxBarTextWidth", 240)))
        readonly property int extra: Theme.bar.iconSlot + C.Style.space(7)
        fixedWidth: root.vertical ? root.barSize : !root.caption ? Theme.bar.iconSlot
            : extra + (cap ? Math.min(root.settings.fixedBarWidth === "On" ? Infinity : captionText.implicitWidth,
                C.Style.space(Math.min(560, Math.max(160, cap)))) : captionText.implicitWidth)
        onPressed: mouseButton => {
            if (!root.svc) return
            if (mouseButton === Qt.MiddleButton) root.svc.transportAction("play")
            else if (mouseButton === Qt.RightButton) {
                if (root.context && root.opened) root.close()
                else { root.context = true; root.open() }
            } else if (root.opened) root.close()
            else if (root.settings.showMiniPlayer === "Off") root.togglePlayer("Full player")
            else root.open()
        }
        onWheelMoved: delta => { if (root.svc && delta) root.svc.transportAction(delta > 0 ? "previous" : "next") }
        Row {
            visible: !!root.caption
            anchors.fill: parent
            Label {
                width: Theme.bar.iconSlot
                height: parent.height
                text: ""
                horizontalAlignment: Text.AlignHCenter
                color: button.foreground
                font.pixelSize: Theme.bar.iconFont
            }
            Item {
                id: slot
                width: Math.max(0, button.width - button.extra)
                height: parent.height
                clip: true
                readonly property bool scroll: root.settings.scrollBarText === "On" && captionText.implicitWidth > width
                    && C.Style.duration(1) > 0 && visible && !root.underFullscreen
                Label {
                    id: captionText
                    width: slot.scroll ? implicitWidth : slot.width
                    height: parent.height
                    color: button.foreground
                    text: root.caption
                    onTextChanged: if (slot.scroll) marquee.restart()
                    SequentialAnimation on x {
                        id: marquee
                        running: slot.scroll
                        loops: Animation.Infinite
                        onStopped: captionText.x = 0
                        PauseAnimation { duration: C.Style.duration(1200) }
                        NumberAnimation {
                            from: 0
                            to: Math.min(0, slot.width - captionText.implicitWidth)
                            duration: C.Style.duration(Math.round(Math.abs(to) * 32 / Math.max(0.25, Math.min(3, Number(root.settings.scrollSpeed) || 1))))
                        }
                        PauseAnimation { duration: C.Style.duration(1000) }
                    }
                }
            }
        }
    }
    Ui.KeyboardPanel {
        id: popup
        anchorItem: button
        bar: root.bar
        owner: root
        open: root.opened && !!root.svc
        borderSpec: C.Border.flat(Theme.popups.border, 1)
        focusTarget: mini
        contentWidth: fittedContentWidth(C.Style.space(350))
        contentHeight: fittedContentHeight(mini.player ? mini.player.implicitHeight : 0)
        Loader {
            id: mini
            anchors.fill: parent
            readonly property var player: item
            active: popup.open
            focus: true
            onActiveChanged: {
                if (active) setSource("qml/bar/MiniPlayer.qml", {svc:root.svc, showing:true, menu:root.context})
                else source = ""
            }
            onLoaded: {
                player.dismiss.connect(root.close)
                player.openFull.connect(root.full)
                player.forceActiveFocus()
            }
        }
    }
}
