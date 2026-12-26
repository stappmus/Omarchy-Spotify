import QtQuick
import QtQuick.Controls
import qs.Commons as C

ListView {
    id: root
    required property var svc
    required property var registry
    clip: true
    model: registry.entries
    ScrollBar.vertical: ScrollBar {}
    FastScrollHandler { parent: root; flickable: root }
    delegate: Rectangle {
        id: row
        required property var modelData
        required property int index
        readonly property var list: ListView.view
        width: list.width
        height: C.Style.space(32)
        color: ListView.isCurrentItem && list.activeFocus ? C.Style.selectedFill : index % 2 ? C.Style.normalFill : "transparent"
        Label {
            height: parent.height
            anchors.left: parent.left
            anchors.leftMargin: 6
            anchors.right: chord.left
            text: row.list.svc.t(row.modelData[0])
        }
        Label {
            id: chord
            anchors.right: parent.right
            anchors.rightMargin: 12
            height: parent.height
            color: C.Color.accent
            text: row.list.registry.chord(row.modelData)
        }
    }
}
