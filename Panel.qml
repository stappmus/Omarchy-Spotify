import QtQuick
import Quickshell
import "qml/components/theme"

Item {
    id: root
    property var shell: null
    property var manifest: null
    property var service: null
    property bool opened: false
    property var payload: ({})

    function open(payloadJson) {
        try { payload = JSON.parse(payloadJson || "{}") || {} } catch (_) { payload = ({}) }
        if (service) {
            for (let w of service.widgets) if (w && w.opened) w.close()
            service.surface("full", true)
        }
        opened = true
        if (loader.page) loader.page.start(payload)
    }
    function close() {
        if (!opened) return
        opened = false
        if (service) {
            service.devicePicker = false
            service.closeFullPlayer()
        }
    }
    function dismiss() {
        close()
        if (shell) shell.hide("quickshell.spotify")
    }
    Component.onDestruction: if (opened) close()
    FloatingWindow {
        id: window
        visible: root.opened
        implicitWidth: 1060
        implicitHeight: 730
        minimumSize: Qt.size(700, 560)
        title: "Omarchy Spotify"
        color: Theme.popups.background
        onVisibleChanged: if (!visible && root.opened) root.dismiss()
        Loader {
            id: loader
            anchors.fill: parent
            active: root.opened && !!root.service
            focus: true
            readonly property var page: item
            onActiveChanged: {
                if (active) setSource("qml/pages/PlayerPage.qml", {svc:root.service})
                else source = ""
            }
            onLoaded: {
                page.dismiss.connect(root.dismiss)
                page.start(root.payload)
            }
        }
    }
}
