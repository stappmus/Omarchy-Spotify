import QtQuick
import qs.Commons as C
import "theme"

Rectangle {
    id: root
    property string label: ""
    property string icon: ""
    property string description: label
    property var registry: null
    property string action: ""
    property bool selected: false
    property bool alignStart: false
    property bool subtle: false
    property int glyphSize: Theme.font.icon
    property int inset: C.Style.space(8)
    readonly property string chord: registry && action ? registry.keys(action) : ""
    readonly property string hint: registry && action ? registry.hint(action) : ""
    readonly property bool hot: mouse.containsMouse
    signal clicked()
    signal secondary()
    implicitWidth: Math.max(30, (icon ? glyph.implicitWidth : 0) + (label ? caption.implicitWidth + inset * 2 : 0) + (icon && label ? content.spacing : 0))
    implicitHeight: Math.max(30, C.Style.space(32))
    color: mouse.pressed ? C.Style.pressedFill : hot ? C.Style.hoverFill
        : selected ? C.Style.selectedAccentFill : "transparent"
    border.width: activeFocus ? 1 : 0
    border.color: C.Color.accent
    focusPolicy: Qt.TabFocus
    opacity: enabled ? 1 : 0.45
    clip: true
    Accessible.role: Accessible.Button
    Accessible.name: description
    Accessible.onPressAction: clicked()
    Keys.onReturnPressed: clicked()
    Keys.onEnterPressed: clicked()
    Row {
        id: content
        anchors.verticalCenter: parent.verticalCenter
        anchors.left: parent.left
        anchors.leftMargin: root.alignStart ? root.inset : Math.max(0, (root.width - implicitWidth) / 2)
        spacing: C.Style.space(7)
        Label {
            id: glyph
            text: root.icon
            visible: !!root.icon
            font.pixelSize: root.glyphSize
            height: root.height
            color: root.selected ? C.Color.accent : Theme.popups.text
        }
        Label {
            id: caption
            text: root.label
            visible: !!root.label
            muted: root.subtle
            width: Math.max(0, Math.min(implicitWidth, root.width - root.inset * 2
                - (root.icon ? glyph.implicitWidth + content.spacing : 0)))
            height: root.height
        }
    }
    Rectangle {
        visible: root.hint !== ""
        anchors.right: parent.right
        anchors.top: parent.top
        width: cap.implicitWidth + 7
        height: cap.implicitHeight + 3
        color: C.Color.accent
        Label { id: cap; anchors.centerIn: parent; text: root.hint; color: C.Color.background; font.bold: true }
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: Qt.PointingHandCursor
        onClicked: event => {
            root.forceActiveFocus(Qt.MouseFocusReason)
            if (event.button === Qt.RightButton) root.secondary()
            else root.clicked()
        }
    }
    Tip {
        message: root.description + (root.chord ? "  ·  " + root.chord : "")
        visible: root.hot && !!message
    }
}
