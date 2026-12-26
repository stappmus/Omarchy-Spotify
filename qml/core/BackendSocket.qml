import QtQuick
import Quickshell
import Quickshell.Io

Item {
    id: root
    visible: false
    readonly property string overridePath: Quickshell.env("OMARCHY_SPOTIFY_SOCKET") || ""
    readonly property string socketPath: overridePath || Quickshell.env("XDG_RUNTIME_DIR") + "/omarchy-spotify/daemon.sock"
    readonly property alias client: protocol
    readonly property var activeSocket: socketLoader.item
    property bool connecting: false
    property bool installing: false
    property bool installWasSetup: false
    property bool updateAvailable: false
    property bool setupNeeded: false
    property string setupStatus: ""
    property string installError: ""
    signal installFailed()
    readonly property string runtime: decodeURIComponent(String(Qt.resolvedUrl("../../packaging/scripts/runtime.sh")).replace(/^file:\/\//, ""))

    function wake() {
        if ((protocol.connected && activeSocket && activeSocket.connected) || connecting || installing) return
        if (protocol.connected) protocol.closed()
        protocol.backoff.stop()
        protocol.suspended = false
        protocol.retries = 0
        setupNeeded = false
        connecting = true
        if (overridePath) connectNow()
        else starter.running = true
    }

    function installRuntime() {
        if (installing || installer.running) return
        installWasSetup = setupNeeded || !protocol.connected
        protocol.suspended = true
        protocol.backoff.stop()
        disconnectSocket()
        installing = true
        installError = ""
        setupStatus = ""
        installer.running = true
    }

    // A failed connect leaves Quickshell's Socket holding a dead QLocalSocket;
    // recreate the Socket via Loader so retries always open a fresh connection.
    function connectNow() {
        if (protocol.suspended || (activeSocket && activeSocket.connected)) return
        connecting = true
        socketLoader.active = false
        socketLoader.active = true
    }

    function disconnectSocket() {
        connecting = false
        socketLoader.active = false
        if (protocol.connected) protocol.closed()
    }

    function check() {
        if (!checker.running) {
            setupStatus = ""
            checker.running = true
        }
    }

    Process {
        id: checker
        command: ["bash", root.runtime, "check"]
        onExited: code => {
            root.setupStatus = code === 0 ? "runtimeReady" : code === 3 ? "runtimeOutdated" : "runtimeMissing"
            if (code === 3) root.updateAvailable = true
            else if (code === 0) root.updateAvailable = false
        }
    }

    Process {
        id: installer
        command: ["bash", root.runtime, "install"]
        onExited: code => {
            root.installing = false
            if (code === 0) {
                root.installError = ""
                root.updateAvailable = false
                root.setupNeeded = false
                root.setupStatus = ""
                root.wake()
            } else {
                root.installError = "installFailed"
                if (root.installWasSetup) {
                    root.setupNeeded = true
                    root.check()
                }
                root.installFailed()
                if (!root.installWasSetup) root.wake()
            }
        }
    }

    Process {
        id: starter
        command: ["systemctl", "--user", "start", "omarchy-spotify.socket"]
        onExited: code => {
            if (code === 0) root.connectNow()
            else {
                root.connecting = false
                root.setupNeeded = true
                root.check()
            }
        }
    }

    Protocol {
        id: protocol
        onSend: line => {
            if (root.activeSocket && root.activeSocket.connected) {
                root.activeSocket.write(line)
                root.activeSocket.flush()
            }
        }
        onRetry: root.connectNow()
        onReopenRequested: Qt.callLater(root.wake)
        onExhausted: {
            root.disconnectSocket()
            root.setupNeeded = true
            root.check()
        }
        onFault: code => {
            root.disconnectSocket()
        }
    }

    Component {
        id: socketComponent
        Socket {
            path: root.socketPath
            connected: false
            parser: SplitParser {
                splitMarker: "\n"
                onRead: data => {
                    protocol.receive(data)
                    if (protocol.suspended) root.disconnectSocket()
                }
            }
            onConnectionStateChanged: {
                root.connecting = false
                if (connected) protocol.opened()
                else if (protocol.connected) protocol.closed()
            }
            onError: {
                root.connecting = false
                if (!protocol.suspended && !protocol.backoff.running) protocol.closed()
            }
        }
    }

    Loader {
        id: socketLoader
        active: false
        sourceComponent: socketComponent
        onLoaded: if (item) item.connected = true
    }
}
