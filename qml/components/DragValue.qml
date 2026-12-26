import QtQuick

QtObject {
    id: root
    property real observed: 0
    property bool live: false
    property real tolerance: 1
    property string contextKey: ""
    property real preview: -1
    property bool dragging: false
    readonly property real value: preview >= 0 ? preview : observed
    signal committed(real amount, bool live)
    onContextKeyChanged: reset()
    onObservedChanged: {
        if (!dragging && settle.running && settle.interval > 350 && Math.abs(observed - preview) <= tolerance) reset()
    }
    function reset() { settle.stop(); dragging = false; preview = -1 }
    function move(amount) {
        settle.stop()
        dragging = true
        if (amount === preview) return
        preview = amount
        if (live) committed(amount, true)
    }
    function release(amount) {
        dragging = false
        preview = amount
        settle.interval = 350
        settle.restart()
        committed(amount, false)
    }
    property Timer settle: Timer {
        onTriggered: {
            if (interval === 350 && Math.abs(root.observed - root.preview) > root.tolerance) {
                interval = 3500
                restart()
            } else root.reset()
        }
    }
}
