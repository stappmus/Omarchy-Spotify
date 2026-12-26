import QtQuick
import "plugin/components" as Spotify

Window {
    width: 400
    height: 400
    visible: true

    QtObject {
        id: service
        property var auth: ({status: "restoring"})
        property var backend: ({installing: false, setupNeeded: false})
        property bool ready: true
        property bool loginBusy: true
        property string action: ""
        function t(key) { return key }
        function problem(code, fallback) { return fallback }
        function authenticate(name) { action = name }
    }

    Spotify.ConnectView { id: setup; svc: service; anchors.fill: parent }
    function visibleButtons(item) {
        let buttons = []
        if (!item.visible) return buttons
        if ("label" in item && item.label) buttons.push(item)
        for (const child of item.children || [])
            buttons = buttons.concat(visibleButtons(child))
        return buttons
    }

    Timer {
        running: true
        onTriggered: {
            if (visibleButtons(setup).length !== 0) {
                console.error("The connection progress view should hide setup actions")
                Qt.exit(1)
                return
            }
            service.backend = {installing: true, setupNeeded: false}
            if (visibleButtons(setup).length !== 0) {
                console.error("The runtime installation spinner should hide redundant actions")
                Qt.exit(1)
                return
            }
            service.backend = {installing: false, setupNeeded: false}
            service.auth = {status: "pairing", pairing_code: "DEMO123"}
            const buttons = visibleButtons(setup)
            const cancel = buttons.find(button => button.label === "cancel")
            if (!cancel || !cancel.enabled) {
                console.error("Pairing should expose an enabled Cancel action")
                Qt.exit(1)
                return
            }
            cancel.clicked()
            if (service.action !== "cancel_login") {
                console.error("Cancel should cancel the pending Spotify login")
                Qt.exit(1)
                return
            }
            console.info("QUICKSHELL_TEST_PASS")
            Qt.quit()
        }
    }
}
