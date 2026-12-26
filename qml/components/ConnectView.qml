import QtQuick
import QtQuick.Layouts
import qs.Commons as C
import "theme"

FocusScope {
    id: root
    required property var svc
    readonly property var auth: svc.auth
    readonly property bool installing: !!svc.backend.installing
    readonly property bool setup: !installing && svc.backend.setupNeeded
    readonly property bool pairing: !installing && !setup && auth.status === "pairing" && !!auth.pairing_code
    readonly property bool busy: !installing && !setup && (!svc.ready || svc.logoutBusy || svc.loginBusy && !pairing)
    readonly property bool cleanupFailed: auth.error_code === "credential_cleanup_failed"
    readonly property bool retry: !installing && !setup && ["offline", "entitlement_unknown", "provider_incompatible", "premium_required"].includes(auth.status)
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
            text: "  " + root.svc.t(root.installing ? "updatingRuntime" : root.setup ? "setup" : root.svc.logoutBusy ? "signingOut" : root.busy ? "connecting" : root.pairing ? "pair" : "connect")
        }
        Label {
            Layout.fillWidth: true
            visible: !root.busy
            muted: true
            maximumLineCount: 5
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
            text: root.installing ? root.svc.t("updatingInfo")
                : root.setup ? root.svc.t(root.svc.backend.installError || root.svc.backend.setupStatus || "runtimeInfo")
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
            visible: root.setup
            selected: true
            Layout.alignment: Qt.AlignHCenter
            label: root.svc.t(root.svc.backend.setupStatus === "runtimeOutdated" ? "updateNow" : "installNow")
            onClicked: root.svc.installOrUpdateRuntime()
        }
        RowLayout {
            Layout.alignment: Qt.AlignHCenter
            visible: !root.busy && !root.installing
            ControlButton {
                selected: !root.setup
                label: root.svc.t(root.setup || root.retry ? "retry" : root.cleanupFailed ? "retrySignOut" : root.pairing ? "browser" : "signIn")
                onClicked: {
                    if (root.setup) root.svc.backend.wake()
                    else if (root.cleanupFailed) root.svc.authenticate("logout")
                    else if (root.pairing) root.svc.openPairing()
                    else root.svc.authenticate(root.retry ? "restore" : "begin_login")
                }
            }
            ControlButton {
                visible: root.setup || root.pairing || root.retry
                label: root.svc.t(root.setup ? "copySetup" : root.retry ? "logout" : "cancel")
                onClicked: {
                    if (root.setup) root.svc.copySetupCommand()
                    else root.svc.authenticate(root.retry ? "logout" : "cancel_login")
                }
            }
        }
    }
}
