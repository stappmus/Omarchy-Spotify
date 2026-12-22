import QtQuick
import qs.Ui
import qs.Commons as C
import "theme"

PanelSlider {
    id: root
    required property var svc
    property bool volume: false
    property alias observed: local.observed
    value: local.value
    maximum: volume ? 100 : Math.max(1, svc.playback.duration_ms || 0)
    enabled: svc.supports(volume ? "volume" : "seek") && (volume || maximum > 1)
    focusPolicy: Qt.TabFocus
    integer: true
    step: volume ? 5 : 10000
    trackColor: C.Style.selectedFill
    fillColor: activeFocus ? C.Color.accent : Theme.popups.text
    knobColor: fillColor
    knobSize: C.Style.space(12)
    trackHeight: C.Style.space(3)
    // Keep one recent sample between frames even on high-rate pointing devices.
    property bool discarded: false
    onDraggingChanged: {
        if (dragging) discarded = false
        else Qt.callLater(function() {
            // A cancelled grab has no released() signal.
            if (!root.dragging && local.dragging) local.reset()
        })
    }
    onMoved: amount => { if (dragging && !discarded) local.move(amount) }
    onReleased: amount => {
        sample.stop()
        if (!discarded) local.release(amount)
        discarded = false
    }
    Timer {
        id: sample
        interval: 65
        onTriggered: if (root.dragging && local.preview >= 0)
            root.svc.rpc("playback.set_volume", {percent: Math.round(local.preview), live: true})
    }
    onRightClicked: if (volume) svc.transportAction("mute")
    Keys.onPressed: event => {
        if (event.modifiers) return
        let key = C.Util.readingKey(event)
        if (key !== Qt.Key_Left && key !== Qt.Key_Right) return
        local.release(Math.min(maximum, Math.max(0, value + (key === Qt.Key_Left ? -step : step))))
        event.accepted = true
    }
    DragValue {
        id: local
        live: root.volume
        tolerance: live ? 1 : 1500
        contextKey: (root.svc.playback.active_device_id || "") + (live ? "" : root.svc.playback.occurrence_id || "")
        onContextKeyChanged: {
            sample.stop()
            if (root.dragging) root.discarded = true
        }
        onCommitted: (amount, live) => {
            if (live) { sample.start(); return }
            if (root.volume) root.svc.rpc("playback.set_volume", {percent: Math.round(amount), live: live})
            else root.svc.seek(amount)
        }
    }
}
