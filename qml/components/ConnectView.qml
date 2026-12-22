import QtQuick
import QtQuick.Layouts
import qs.Commons as C
import "theme"

FocusScope {
    id: root
    required property var svc
    readonly property var auth: svc.auth
    readonly property bool setup: svc.backend.setupNeeded
    readonly property bool pairing: auth.status === "pairing" && !!auth.pairing_code
    readonly property bool busy: !setup && (!svc.ready || svc.loginBusy && !pairing)
    readonly property bool retry: ["offline", "entitlement_unknown", "provider_incompatible", "premium_required"].includes(auth.status)
    implicitHeight: form.implicitHeight + 16
    clip: true
    ColumnLayout {
        id: form
        anchors.centerIn: parent
        width: Math.min(parent.width - 8, C.Style.space(440))
        spacing: C.Style.space(10)
        Label {
            Layout.fillWidth: true
            font.pixelSize: Theme.font.heading
            font.bold: true
            horizontalAlignment: Text.AlignHCenter
            text: "  " + root.svc.t(root.setup ? "setup" : root.busy ? "connecting" : root.pairing ? "pair" : "connect")
        }
        Label {
            Layout.fillWidth: true
            visible: !root.busy
            muted: true
            maximumLineCount: 5
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
            text: root.setup ? root.svc.t(root.svc.backend.setupStatus || "runtimeInfo")
                : root.pairing ? root.svc.t("pairInfo") : root.svc.problem(root.auth.error_code || root.auth.status,
                    root.auth.error_message || root.svc.t("welcome"))
        }
        RowLayout {
            Layout.alignment: Qt.AlignHCenter
            visible: root.pairing
            Label { font.pixelSize: Theme.font.display; font.bold: true; text: root.auth.pairing_code || "" }
            ControlButton { label: root.svc.t("copy"); onClicked: root.svc.copy(root.auth.pairing_code) }
        }
        ControlButton {
            visible: root.setup && root.svc.backend.setupStatus === "runtimeMissing"
            Layout.alignment: Qt.AlignHCenter
            label: root.svc.t("copySetup")
            onClicked: root.svc.copySetupCommand()
        }
        RowLayout {
            Layout.alignment: Qt.AlignHCenter
            visible: !root.busy
            ControlButton {
                selected: true
                label: root.svc.t(root.setup || root.retry ? "retry" : root.pairing ? "browser" : "signIn")
                onClicked: {
                    if (root.setup) root.svc.backend.wake()
                    else if (root.pairing) root.svc.openPairing()
                    else root.svc.authenticate(root.retry ? "restore" : "begin_login")
                }
            }
            ControlButton {
                visible: root.setup || root.pairing || root.retry
                label: root.svc.t(root.setup ? "check" : root.retry ? "logout" : "cancel")
                onClicked: {
                    if (root.setup) root.svc.backend.check()
                    else root.svc.authenticate(root.retry ? "logout" : "cancel_login")
                }
            }
        }
    }
}
