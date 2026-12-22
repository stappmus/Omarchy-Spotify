import QtQuick
import QtQuick.Layouts
import qs.Commons as C
import "../components"
import "../core"

FocusScope {
    id: card
    required property var svc
    required property bool showing
    property bool help: false
    property bool menu: false
    signal openFull(var payload)
    signal dismiss()
    implicitHeight: (help ? C.Style.space(288) : menu ? options.implicitHeight
        : svc.signedIn ? controls.implicitHeight : login.implicitHeight + C.Style.space(40))
        + (message.visible ? message.implicitHeight + 6 : 0)
        + (updateBar.visible ? updateBar.implicitHeight + 6 : 0)
    clip: true
    ActionRegistry {
        id: shortcuts
        mini: true
        hints: card.svc.settings.shortcutHints !== "Off"
        lyrics: card.svc.showLyrics
    }
    function run(id) {
        let item = svc.now
        if (id === "escape") {
            if (help || menu) { help = menu = false; forceActiveFocus() }
            else dismiss()
        } else if (id === "help") {
            menu = false
            help = !help
            if (help) list.forceActiveFocus()
        } else if (id === "open") openFull({})
        else if (!help && !menu) {
            if (id === "artist" && item.artists && item.artists.length)
                openFull({tab: "artist", item: item.artists[0]})
            else if (id === "album" && item.album && item.album.id)
                openFull({tab: "album", item: item.album})
            else svc.transportAction(id)
        }
    }
    onActiveFocusChanged: if (!activeFocus) shortcuts.held = 0
    onShowingChanged: if (!showing) { help = menu = false; shortcuts.held = 0 }
    Keys.onPressed: event => {
        if (shortcuts.modifier(event.key, true)) return
        let id = shortcuts.match(C.Util.readingKey(event), event.modifiers)
        if (id) {
            if (!event.isAutoRepeat || ["up","down","forward","rewind"].includes(id)) run(id)
            event.accepted = true
        } else if (!event.modifiers && Window.window && Window.window.activeFocusItem) {
            let key = C.Util.readingKey(event)
            if ([Qt.Key_Left,Qt.Key_Right,Qt.Key_Up,Qt.Key_Down].includes(key)) {
                Window.window.activeFocusItem.nextItemInFocusChain(key === Qt.Key_Right || key === Qt.Key_Down).forceActiveFocus(Qt.TabFocusReason)
                event.accepted = true
            }
        }
    }
    Keys.onReleased: event => shortcuts.modifier(event.key, false)
    ColumnLayout {
        anchors.fill: parent
        spacing: 6
        RowLayout {
            id: updateBar
            visible: card.svc.signedIn && card.svc.backend.updateAvailable && !card.svc.backend.installing
            Layout.fillWidth: true
            spacing: 6
            Label {
                Layout.fillWidth: true
                maximumLineCount: 1
                color: C.Color.accent
                text: card.svc.t("runtimeOutdatedShort")
            }
            ControlButton {
                selected: true
                label: card.svc.t("updateShort")
                onClicked: card.svc.installOrUpdateRuntime()
            }
        }
        Label {
            id: message
            Layout.fillWidth: true
            maximumLineCount: 2
            wrapMode: Text.Wrap
            visible: !!text
            text: card.svc.notice || card.svc.playback.error_message || ""
            color: card.svc.errorCode ? C.Color.urgent : C.Color.accent
        }
        ColumnLayout {
            id: options
            visible: card.menu
            Layout.fillWidth: true
            ControlButton {
                Layout.fillWidth: true
                label: card.svc.t("open")
                icon: "󰏌"
                onClicked: card.openFull({})
            }
            ControlButton {
                Layout.fillWidth: true
                label: card.svc.t("stop")
                enabled: card.svc.signedIn && card.svc.receiver.lifecycle !== "stopped"
                onClicked: { card.svc.rpc("playback.stop_local"); card.dismiss() }
            }
            ControlButton { Layout.fillWidth: true; label: card.svc.t("help"); onClicked: card.run("help") }
        }
        HelpList {
            id: list
            visible: card.help
            Layout.fillWidth: true
            Layout.fillHeight: true
            svc: card.svc
            registry: shortcuts
        }
        Player {
            id: controls
            visible: !card.help && !card.menu && card.svc.signedIn
            Layout.fillWidth: true
            Layout.fillHeight: true
            svc: card.svc
            showing: card.showing
            registry: shortcuts
            mini: true
            onAction: name => card.run(name)
        }
        ConnectView {
            id: login
            Layout.fillWidth: true
            Layout.fillHeight: true
            visible: !card.help && !card.menu && !card.svc.signedIn
            svc: card.svc
        }
        ControlButton {
            Layout.alignment: Qt.AlignRight
            visible: card.help || login.visible
            label: card.svc.t(card.help ? "back" : "open")
            onClicked: card.run(card.help ? "escape" : "open")
        }
    }
}
