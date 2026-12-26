pragma Singleton
import QtQuick
import qs.Commons as C

// These token groups are exported by Omarchy as dynamic QtObjects.
QtObject {
    readonly property var font: C.Style.font
    readonly property var bar: C.Style.bar
    readonly property var popups: C.Color.popups
    readonly property var tooltip: C.Color.tooltip
}
